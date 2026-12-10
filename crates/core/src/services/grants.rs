//! Recipient-based sharing (FL-20 "final look", decision D-02
//! APPROVED; doc 10 §7.9).
//!
//! A *grant* gives one user (the grantee) a role on one node (a file
//! or a folder). Grants live in their own `grants` table (migration
//! 0026) — the `shares` table stays link-only, and the two id spaces
//! never mix: grant endpoints resolve ids against `grants` only,
//! link-share endpoints against `shares` only (a link-share id passed
//! to a grant endpoint is `NotFound`, and vice versa).
//!
//! Roles (FL-21): `viewer` (read + download) and `editor` (read +
//! upload + edit + delete). There is no `uploader` grant role.
//! A folder grant covers the whole subtree, with no per-child
//! overrides in v1: a child inherits the nearest granted ancestor's
//! role, and a direct grant on the child itself wins over any
//! inherited one. Revoking a folder grant revokes the whole subtree
//! at once. A grant never grants access to a trashed node, and a
//! permanently deleted node drops out of Shared-with-me (its grant
//! row is left for a later cleanup sweep; it grants nothing).
//!
//! Only the node's owner (or an admin) may create, change or revoke
//! a grant on it. Creating a grant emits `share.permission_granted`
//! and a `share.granted` notification to the grantee (FL-22);
//! revoking emits `share.permission_revoked` and notifies nobody.
//! Uploads into a granted folder are owned by the *folder's* owner,
//! not the uploader (see `files::finalize_upload`), so the grantor
//! keeps seeing them in their own listings.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::audit::{ActivityEvent, ActorKind, Outcome, record as audit_record};
use crate::config::{FILE_PATH_MAX_DEPTH, PAGE_OVERFETCH_ROWS};
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::services::notifications::notify_share_granted;
use crate::types::{Cursor, Id, Page, SortOrder};

use super::{Actor, RequestMeta, file_snapshot, folder_snapshot};

/// Grant role (FL-21). The stored string is the contract; only
/// `viewer` and `editor` exist for grants (no `uploader`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantRole {
    Viewer,
    Editor,
}

impl GrantRole {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Editor => "editor",
        }
    }

    /// Parse a stored or client-supplied string.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "viewer" => Ok(Self::Viewer),
            "editor" => Ok(Self::Editor),
            _ => Err(AppError::validation_failed("share.invalid_role")),
        }
    }

    /// Whether the role may read the target's metadata/content.
    /// Both grant roles may.
    pub fn can_read(&self) -> bool {
        true
    }

    /// Whether the role may download. Both grant roles may
    /// (`hide_download` semantics do not apply to grants).
    pub fn can_download(&self) -> bool {
        true
    }

    /// Whether the role may upload into the target (editors only).
    pub fn can_upload(&self) -> bool {
        matches!(self, Self::Editor)
    }

    /// Whether the role may edit or delete inside the target
    /// (editors only).
    pub fn can_edit(&self) -> bool {
        matches!(self, Self::Editor)
    }

    /// All roles, for tests and admin tooling.
    pub fn all() -> [GrantRole; 2] {
        [Self::Viewer, Self::Editor]
    }
}

/// One grant row, as returned by the API.
#[derive(Debug, Clone, Serialize)]
pub struct Grant {
    pub id: String,
    /// `"file"` or `"folder"`.
    pub node_kind: String,
    pub node_id: String,
    pub grantee_user_id: String,
    pub role: GrantRole,
    pub granted_by: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct GrantRow {
    id: String,
    node_kind: String,
    node_id: String,
    grantee_user_id: String,
    role: String,
    granted_by: String,
    created_at: i64,
}

impl GrantRow {
    fn into_grant(self) -> AppResult<Grant> {
        Ok(Grant {
            id: self.id,
            node_kind: self.node_kind,
            node_id: self.node_id,
            grantee_user_id: self.grantee_user_id,
            role: GrantRole::from_db_value(&self.role)?,
            granted_by: self.granted_by,
            created_at: self.created_at,
        })
    }
}

/// Client-supplied grant creation body (`POST /api/v1/nodes/{id}/shares`).
#[derive(Debug, Clone, Deserialize)]
pub struct CreateGrantRequest {
    /// The user the node is shared with (a user id, never an email:
    /// recipient identity is the user id).
    pub grantee_user_id: String,
    /// `viewer` | `editor`.
    pub role: String,
}

/// Fields a granter may change on an existing grant
/// (`PATCH /api/v1/shares/{share_id}` when the id is a grant id).
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateGrantRequest {
    pub role: String,
}

/// One node shared with the caller, as listed by
/// `GET /api/v1/shared-with-me`: the grant plus the node's name and,
/// for files, its category and current size.
#[derive(Debug, Clone, Serialize)]
pub struct SharedWithMeItem {
    /// The grant id (used to change or revoke the grant).
    pub id: String,
    pub node_id: String,
    /// `"file"` or `"folder"`.
    pub kind: String,
    pub name: String,
    pub role: GrantRole,
    pub granted_by: String,
    pub created_at: i64,
    /// File category (`image` | `audio` | `video` | `other`);
    /// absent for folders.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Current size in bytes; absent for folders.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<i64>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct SharedWithMeRow {
    id: String,
    node_kind: String,
    node_id: String,
    role: String,
    granted_by: String,
    created_at: i64,
    node_name: Option<String>,
    file_category: Option<String>,
    file_size: Option<i64>,
}

/// Direct grants on a batch of nodes, split by node kind (file ids
/// and folder ids share one id space, so the two maps stay separate).
#[derive(Debug, Clone, Default)]
pub struct DirectGrantRoles {
    pub files: HashMap<String, GrantRole>,
    pub folders: HashMap<String, GrantRole>,
}

/// The grantee's role on one file: a direct grant on the file, else
/// the role inherited from the nearest granted ancestor folder.
pub async fn grant_role_for_file(
    db: &Db,
    user_id: &str,
    file_id: &str,
) -> AppResult<Option<GrantRole>> {
    let direct: Option<String> = sqlx::query_scalar(
        "SELECT role FROM grants WHERE node_kind = 'file' AND node_id = ? AND grantee_user_id = ?",
    )
    .bind(file_id)
    .bind(user_id)
    .fetch_optional(db.pool())
    .await?;
    if let Some(role) = direct {
        return Ok(Some(GrantRole::from_db_value(&role)?));
    }
    let folder_id: Option<String> = sqlx::query_scalar("SELECT folder_id FROM files WHERE id = ?")
        .bind(file_id)
        .fetch_optional(db.pool())
        .await?;
    let Some(folder_id) = folder_id else {
        return Ok(None);
    };
    inherited_role_for_folder(db, user_id, &folder_id).await
}

/// The grantee's role on one folder: a direct grant on the folder,
/// else the role inherited from the nearest granted ancestor folder.
pub async fn grant_role_for_folder(
    db: &Db,
    user_id: &str,
    folder_id: &str,
) -> AppResult<Option<GrantRole>> {
    inherited_role_for_folder(db, user_id, folder_id).await
}

/// The role inherited from the nearest granted ancestor of
/// `folder_id` (the folder itself first), walking up the folder tree.
/// Bounded by [`FILE_PATH_MAX_DEPTH`], so a corrupt cycle cannot
/// loop forever.
pub async fn inherited_role_for_folder(
    db: &Db,
    user_id: &str,
    folder_id: &str,
) -> AppResult<Option<GrantRole>> {
    let mut current: Option<String> = Some(folder_id.to_string());
    let mut depth: u32 = 0;
    while let Some(folder) = current {
        let role: Option<String> = sqlx::query_scalar(
            "SELECT role FROM grants WHERE node_kind = 'folder' AND node_id = ? AND grantee_user_id = ?",
        )
        .bind(&folder)
        .bind(user_id)
        .fetch_optional(db.pool())
        .await?;
        if let Some(role) = role {
            return Ok(Some(GrantRole::from_db_value(&role)?));
        }
        if depth >= FILE_PATH_MAX_DEPTH {
            break;
        }
        depth += 1;
        let parent: Option<Option<String>> =
            sqlx::query_scalar("SELECT parent_id FROM folders WHERE id = ?")
                .bind(&folder)
                .fetch_optional(db.pool())
                .await?;
        current = parent.flatten();
    }
    Ok(None)
}

/// The ids of files directly granted to `user_id` (FL-21 library
/// views: direct file grants are visible across all folders).
pub async fn granted_file_ids(db: &Db, user_id: &str) -> AppResult<Vec<String>> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT node_id FROM grants WHERE grantee_user_id = ? AND node_kind = 'file'",
    )
    .bind(user_id)
    .fetch_all(db.pool())
    .await?;
    Ok(ids)
}

/// Direct grants on a batch of nodes, in two bulk queries (one per
/// node kind). Used by listing enrichment, so a page costs two
/// queries, never one per row.
pub async fn direct_grant_roles(
    db: &Db,
    user_id: &str,
    file_ids: &[String],
    folder_ids: &[String],
) -> AppResult<DirectGrantRoles> {
    let mut out = DirectGrantRoles::default();
    if !file_ids.is_empty() {
        let mut builder = sqlx::QueryBuilder::new(
            "SELECT node_id, role FROM grants WHERE node_kind = 'file' AND grantee_user_id = ",
        );
        builder.push_bind(user_id);
        builder.push(" AND node_id IN (");
        {
            let mut separated = builder.separated(", ");
            for id in file_ids {
                separated.push_bind(id);
            }
        }
        builder.push(")");
        let rows: Vec<(String, String)> = builder.build_query_as().fetch_all(db.pool()).await?;
        for (id, role) in rows {
            out.files.insert(id, GrantRole::from_db_value(&role)?);
        }
    }
    if !folder_ids.is_empty() {
        let mut builder = sqlx::QueryBuilder::new(
            "SELECT node_id, role FROM grants WHERE node_kind = 'folder' AND grantee_user_id = ",
        );
        builder.push_bind(user_id);
        builder.push(" AND node_id IN (");
        {
            let mut separated = builder.separated(", ");
            for id in folder_ids {
                separated.push_bind(id);
            }
        }
        builder.push(")");
        let rows: Vec<(String, String)> = builder.build_query_as().fetch_all(db.pool()).await?;
        for (id, role) in rows {
            out.folders.insert(id, GrantRole::from_db_value(&role)?);
        }
    }
    Ok(out)
}

/// Every folder id inside the caller's granted folder subtrees,
/// mapped to the role that grants it. Nearest grant wins: grants are
/// applied deepest-folder-first, and a folder already claimed by a
/// nearer grant keeps that role. One subtree CTE per folder grant;
/// grants per user are few, and a subtree expansion is one query.
/// Used by search and `list_all_files` to decide visibility without
/// one ancestor walk per row.
pub async fn granted_subtree_roles(
    db: &Db,
    user_id: &str,
) -> AppResult<HashMap<String, GrantRole>> {
    let grants: Vec<(String, String)> = sqlx::query_as(
        "SELECT node_id, role FROM grants WHERE node_kind = 'folder' AND grantee_user_id = ?",
    )
    .bind(user_id)
    .fetch_all(db.pool())
    .await?;
    // Deepest granted folder first, so the nearest grant claims each
    // folder before a broader one can.
    let mut with_depth: Vec<(u32, String, GrantRole)> = Vec::with_capacity(grants.len());
    for (folder_id, role) in grants {
        let role = GrantRole::from_db_value(&role)?;
        let mut depth: u32 = 0;
        let mut current: Option<String> = Some(folder_id.clone());
        while let Some(folder) = current {
            if depth >= FILE_PATH_MAX_DEPTH {
                break;
            }
            depth += 1;
            let parent: Option<Option<String>> =
                sqlx::query_scalar("SELECT parent_id FROM folders WHERE id = ?")
                    .bind(&folder)
                    .fetch_optional(db.pool())
                    .await?;
            current = parent.flatten();
        }
        with_depth.push((depth, folder_id, role));
    }
    with_depth.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out: HashMap<String, GrantRole> = HashMap::new();
    for (_, folder_id, role) in with_depth {
        let ids = super::files::subtree_folder_ids(db.pool(), &folder_id).await?;
        for id in ids {
            out.entry(id).or_insert(role);
        }
    }
    Ok(out)
}

/// Whether `actor` may edit the node owned by `owner_id` (rename,
/// move, trash, restore, permanent delete, upload into it): the
/// owner, an admin, or an editor grant on the node. A viewer grant
/// (or no grant) is `Forbidden`; a missing node is the caller's
/// `NotFound` (the caller loaded the node first).
pub async fn require_edit(
    db: &Db,
    actor: &Actor,
    node_kind: &str,
    node_id: &str,
    owner_id: &str,
) -> AppResult<()> {
    if actor.is_admin || owner_id == actor.user_id {
        return Ok(());
    }
    let role = match node_kind {
        "file" => grant_role_for_file(db, &actor.user_id, node_id).await?,
        "folder" => grant_role_for_folder(db, &actor.user_id, node_id).await?,
        _ => return Err(AppError::validation_failed("share.invalid_node_kind")),
    };
    match role {
        Some(role) if role.can_edit() => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}

async fn find_grant_row(db: &Db, grant_id: &str) -> AppResult<Option<GrantRow>> {
    let row: Option<GrantRow> = sqlx::query_as("SELECT * FROM grants WHERE id = ?")
        .bind(grant_id)
        .fetch_optional(db.pool())
        .await?;
    Ok(row)
}

/// Whether a user id exists (recipient identity check for grants).
async fn user_exists(db: &Db, user_id: &str) -> AppResult<bool> {
    let found: Option<i64> = sqlx::query_scalar("SELECT 1 FROM users WHERE id = ? LIMIT 1")
        .bind(user_id)
        .fetch_optional(db.pool())
        .await?;
    Ok(found.is_some())
}

/// Resolve a node id to its kind and owner: a live file first, then a
/// folder. `Ok(None)` when the id names nothing (no existence oracle:
/// the caller answers `NotFound` either way).
async fn resolve_node_owner(db: &Db, node_id: &str) -> AppResult<Option<(String, String)>> {
    if let Some(owner_id) = super::file_owner_id(db, node_id).await? {
        return Ok(Some(("file".to_string(), owner_id)));
    }
    if let Some(owner_id) = super::folder_owner_id(db, node_id).await? {
        // A trashed folder cannot be shared: its owner lookup has no
        // deleted filter, so check the flag explicitly.
        let is_deleted: Option<i64> =
            sqlx::query_scalar("SELECT is_deleted FROM folders WHERE id = ?")
                .bind(node_id)
                .fetch_optional(db.pool())
                .await?;
        if is_deleted.unwrap_or(0) != 0 {
            return Ok(None);
        }
        return Ok(Some(("folder".to_string(), owner_id)));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn grant_event(
    action: &str,
    actor: &Actor,
    grant: &Grant,
    file_id: Option<&str>,
    file_name: Option<&str>,
    file_path: Option<&str>,
    details: serde_json::Value,
    meta: &RequestMeta,
) -> ActivityEvent {
    ActivityEvent {
        actor_id: Some(actor.user_id.clone()),
        actor_kind: ActorKind::User,
        actor_label: None,
        actor_ip: meta.actor_ip.clone(),
        user_agent: meta.user_agent.clone(),
        action: action.to_string(),
        target_type: Some(grant.node_kind.clone()),
        target_id: Some(grant.id.clone()),
        file_id: file_id.map(str::to_string),
        outcome: Outcome::Success,
        file_name_snapshot: file_name.map(str::to_string),
        file_path_snapshot: file_path.map(str::to_string),
        version_id: None,
        details,
        correlation_id: meta.correlation_id.clone(),
    }
}

/// Create (or re-grant) a grant on one node
/// (`POST /api/v1/nodes/{id}/shares`, doc 10 §7.9). Only the node's
/// owner (or an admin) may grant. Re-granting the same node to the
/// same user updates the role instead of duplicating the row.
/// Emits `share.permission_granted` and a `share.granted`
/// notification to the grantee, in the same transaction as the row.
pub async fn create_grant(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    node_id: &str,
    req: &CreateGrantRequest,
) -> AppResult<Grant> {
    let role = GrantRole::from_db_value(&req.role)?;
    let (node_kind, owner_id) = resolve_node_owner(db, node_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !actor.is_admin && owner_id != actor.user_id {
        return Err(AppError::Forbidden);
    }
    if req.grantee_user_id == actor.user_id {
        return Err(AppError::validation_failed("share.grant_self"));
    }
    if !user_exists(db, &req.grantee_user_id).await? {
        return Err(AppError::validation_failed("share.unknown_grantee"));
    }
    let existing: Option<(String, String)> = sqlx::query_as(
        "SELECT id, role FROM grants WHERE node_kind = ? AND node_id = ? AND grantee_user_id = ?",
    )
    .bind(&node_kind)
    .bind(node_id)
    .bind(&req.grantee_user_id)
    .fetch_optional(db.pool())
    .await?;
    let (grant_id, is_update) = match &existing {
        Some((id, _)) => (id.clone(), true),
        None => (Id::new().to_string(), false),
    };
    let now_ms = now_epoch_ms();
    let (file_name, file_path) = match node_kind.as_str() {
        "file" => file_snapshot(db, node_id).await?,
        _ => folder_snapshot(db, node_id).await?,
    };
    let grant = Grant {
        id: grant_id.clone(),
        node_kind: node_kind.clone(),
        node_id: node_id.to_string(),
        grantee_user_id: req.grantee_user_id.clone(),
        role,
        granted_by: actor.user_id.clone(),
        created_at: now_ms,
    };
    let mut tx = db.pool().begin().await?;
    sqlx::query(
        "INSERT INTO grants (id, node_kind, node_id, grantee_user_id, role, granted_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(node_kind, node_id, grantee_user_id) DO UPDATE SET role = excluded.role",
    )
    .bind(&grant_id)
    .bind(&node_kind)
    .bind(node_id)
    .bind(&req.grantee_user_id)
    .bind(role.as_str())
    .bind(&actor.user_id)
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    let event = grant_event(
        "share.permission_granted",
        actor,
        &grant,
        if node_kind == "file" {
            Some(node_id)
        } else {
            None
        },
        file_name.as_deref(),
        file_path.as_deref(),
        json!({
            "grantee_user_id": req.grantee_user_id,
            "role": role.as_str(),
            "updated": is_update,
        }),
        meta,
    );
    audit_record(&mut tx, &event).await?;
    notify_share_granted(
        &mut tx,
        &req.grantee_user_id,
        &actor.user_id,
        if node_kind == "file" {
            Some(node_id)
        } else {
            None
        },
        if node_kind == "folder" {
            Some(node_id)
        } else {
            None
        },
    )
    .await?;
    tx.commit().await?;
    Ok(grant)
}

/// Change a grant's role (`PATCH /api/v1/shares/{share_id}` when the
/// id is a grant id). Only the granter (or an admin) may change it.
/// Emits `share.permission_granted` with `updated: true` (the role
/// changed, the permission still exists); no notification is sent
/// for a role change — only the original grant notifies (FL-22).
pub async fn update_grant(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    grant_id: &str,
    req: &UpdateGrantRequest,
) -> AppResult<Grant> {
    let role = GrantRole::from_db_value(&req.role)?;
    let row = find_grant_row(db, grant_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut grant = row.into_grant()?;
    if !actor.is_admin && grant.granted_by != actor.user_id {
        return Err(AppError::Forbidden);
    }
    let previous_role = grant.role;
    let (file_name, file_path) = match grant.node_kind.as_str() {
        "file" => file_snapshot(db, &grant.node_id).await?,
        _ => folder_snapshot(db, &grant.node_id).await?,
    };
    let mut tx = db.pool().begin().await?;
    sqlx::query("UPDATE grants SET role = ? WHERE id = ?")
        .bind(role.as_str())
        .bind(grant_id)
        .execute(&mut *tx)
        .await?;
    grant.role = role;
    let event = grant_event(
        "share.permission_granted",
        actor,
        &grant,
        if grant.node_kind == "file" {
            Some(grant.node_id.as_str())
        } else {
            None
        },
        file_name.as_deref(),
        file_path.as_deref(),
        json!({
            "grantee_user_id": grant.grantee_user_id,
            "role": role.as_str(),
            "previous_role": previous_role.as_str(),
            "updated": true,
        }),
        meta,
    );
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(grant)
}

/// Revoke a grant (`DELETE /api/v1/shares/{share_id}` when the id is
/// a grant id). Only the granter (or an admin) may revoke. Emits
/// `share.permission_revoked`; no notification is sent on revoke
/// (FL-20/FL-22: revocation is silent).
pub async fn revoke_grant(
    db: &Db,
    actor: &Actor,
    meta: &RequestMeta,
    grant_id: &str,
) -> AppResult<Grant> {
    let row = find_grant_row(db, grant_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let grant = row.into_grant()?;
    if !actor.is_admin && grant.granted_by != actor.user_id {
        return Err(AppError::Forbidden);
    }
    let (file_name, file_path) = match grant.node_kind.as_str() {
        "file" => file_snapshot(db, &grant.node_id).await?,
        _ => folder_snapshot(db, &grant.node_id).await?,
    };
    let mut tx = db.pool().begin().await?;
    sqlx::query("DELETE FROM grants WHERE id = ?")
        .bind(grant_id)
        .execute(&mut *tx)
        .await?;
    let event = grant_event(
        "share.permission_revoked",
        actor,
        &grant,
        if grant.node_kind == "file" {
            Some(grant.node_id.as_str())
        } else {
            None
        },
        file_name.as_deref(),
        file_path.as_deref(),
        json!({
            "grantee_user_id": grant.grantee_user_id,
            "role": grant.role.as_str(),
        }),
        meta,
    );
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(grant)
}

/// Whether a grant id exists (route dispatch: `PATCH/DELETE
/// /api/v1/shares/{share_id}` serves grants AND link shares from one
/// path, so the handler checks the grants table first and falls
/// through to the link-share handlers when the id is not a grant).
pub async fn grant_exists(db: &Db, grant_id: &str) -> AppResult<bool> {
    let found: Option<i64> = sqlx::query_scalar("SELECT 1 FROM grants WHERE id = ? LIMIT 1")
        .bind(grant_id)
        .fetch_optional(db.pool())
        .await?;
    Ok(found.is_some())
}

/// List the grants on one node, for its owner (or an admin)
/// (`GET /api/v1/nodes/{id}/shares`). A grantee sees nothing here:
/// their view is Shared-with-me.
pub async fn list_grants_for_node(db: &Db, actor: &Actor, node_id: &str) -> AppResult<Vec<Grant>> {
    let (_, owner_id) = resolve_node_owner(db, node_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !actor.is_admin && owner_id != actor.user_id {
        return Err(AppError::Forbidden);
    }
    let rows: Vec<GrantRow> =
        sqlx::query_as("SELECT * FROM grants WHERE node_id = ? ORDER BY created_at DESC, id DESC")
            .bind(node_id)
            .fetch_all(db.pool())
            .await?;
    let mut grants = Vec::with_capacity(rows.len());
    for row in rows {
        grants.push(row.into_grant()?);
    }
    Ok(grants)
}

/// List the nodes shared with the caller (`GET /api/v1/shared-with-me`,
/// doc 10 §7.9), newest grant first. Cursor-paginated on
/// `(created_at, id)` via the shared [`Cursor`]. Nodes that were
/// permanently deleted (or trashed) since the grant was made are
/// skipped: their grant rows grant nothing and are left for a later
/// cleanup sweep.
pub async fn list_shared_with_me(
    db: &Db,
    actor: &Actor,
    page_size: u32,
    order: SortOrder,
    cursor: Option<Cursor>,
) -> AppResult<Page<SharedWithMeItem>> {
    let fetch = i64::from(page_size) + PAGE_OVERFETCH_ROWS;
    let mut query = sqlx::QueryBuilder::new(
        "SELECT g.id, g.node_kind, g.node_id, g.role, g.granted_by, g.created_at, \
         COALESCE(f.name, fo.name) AS node_name, \
         f.category AS file_category, v.size_bytes AS file_size \
         FROM grants g \
         LEFT JOIN files f ON f.id = g.node_id AND g.node_kind = 'file' \
         LEFT JOIN folders fo ON fo.id = g.node_id AND g.node_kind = 'folder' \
         LEFT JOIN versions v ON v.id = f.current_version_id \
         WHERE g.grantee_user_id = ",
    );
    query.push_bind(&actor.user_id);
    query.push(
        " AND ((f.id IS NOT NULL AND f.is_deleted = 0) \
         OR (fo.id IS NOT NULL AND fo.is_deleted = 0))",
    );
    if let Some(cursor) = &cursor {
        let op = order.keyset_op();
        query.push(" AND (g.created_at ");
        query.push(op);
        query.push(" ");
        query.push_bind(cursor.created_at_ms);
        query.push(" OR (g.created_at = ");
        query.push_bind(cursor.created_at_ms);
        query.push(" AND g.id ");
        query.push(op);
        query.push(" ");
        query.push_bind(&cursor.id);
        query.push("))");
    }
    query.push(" ORDER BY g.created_at ");
    query.push(order.sql());
    query.push(", g.id ");
    query.push(order.sql());
    query.push(" LIMIT ");
    query.push_bind(fetch);
    let rows: Vec<SharedWithMeRow> = query.build_query_as().fetch_all(db.pool()).await?;
    let has_more = rows.len() > page_size as usize;
    let mut items: Vec<SharedWithMeItem> = Vec::with_capacity(rows.len());
    for row in rows.into_iter().take(page_size as usize) {
        let Some(name) = row.node_name else {
            continue;
        };
        items.push(SharedWithMeItem {
            id: row.id,
            node_id: row.node_id,
            kind: row.node_kind,
            name,
            role: GrantRole::from_db_value(&row.role)?,
            granted_by: row.granted_by,
            created_at: row.created_at,
            category: row.file_category,
            size_bytes: row.file_size,
        });
    }
    let next_page_token = if has_more {
        items.last().map(|item| {
            Cursor {
                created_at_ms: item.created_at,
                id: item.id.clone(),
            }
            .encode()
        })
    } else {
        None
    };
    Ok(Page {
        items,
        next_page_token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::SqlitePool;

    const TEST_OWNER_ID: &str = "user-owner";
    const TEST_GRANTEE_ID: &str = "user-grantee";
    const TEST_GRANTEE_2_ID: &str = "user-grantee-2";

    async fn test_db() -> Db {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrations must apply");
        Db::from_pool(pool)
    }

    async fn seed_user(db: &Db, id: &str) {
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, created_at, updated_at) \
             VALUES (?, ?, 'x', 'Test', 0, 0)",
        )
        .bind(id)
        .bind(format!("{id}@example.invalid"))
        .execute(db.pool())
        .await
        .expect("seed user");
    }

    async fn seed_folder(db: &Db, id: &str, parent_id: Option<&str>, owner: &str, name: &str) {
        sqlx::query(
            "INSERT INTO folders (id, parent_id, owner_id, name, version, is_deleted, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 1, 0, 0, 0)",
        )
        .bind(id)
        .bind(parent_id)
        .bind(owner)
        .bind(name)
        .execute(db.pool())
        .await
        .expect("seed folder");
    }

    async fn seed_file(db: &Db, id: &str, folder_id: &str, owner: &str, name: &str) {
        sqlx::query(
            "INSERT INTO files (id, folder_id, owner_id, name, category, is_deleted, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'other', 0, 0, 0)",
        )
        .bind(id)
        .bind(folder_id)
        .bind(owner)
        .bind(name)
        .execute(db.pool())
        .await
        .expect("seed file");
    }

    fn meta() -> RequestMeta {
        RequestMeta::default()
    }

    #[test]
    fn grant_role_capability_matrix_matches_fl_21() {
        assert!(GrantRole::Viewer.can_read());
        assert!(GrantRole::Viewer.can_download());
        assert!(!GrantRole::Viewer.can_upload());
        assert!(!GrantRole::Viewer.can_edit());
        assert!(GrantRole::Editor.can_read());
        assert!(GrantRole::Editor.can_download());
        assert!(GrantRole::Editor.can_upload());
        assert!(GrantRole::Editor.can_edit());
    }

    #[test]
    fn grant_roles_round_trip_and_reject_uploader() {
        for role in GrantRole::all() {
            assert_eq!(GrantRole::from_db_value(role.as_str()).expect("role"), role);
        }
        // The link-share `uploader` role is not a grant role.
        assert!(GrantRole::from_db_value("uploader").is_err());
        assert!(GrantRole::from_db_value("owner").is_err());
    }

    #[tokio::test]
    async fn create_grant_lists_in_shared_with_me_and_revoke_removes_it() {
        let db = test_db().await;
        for user in [TEST_OWNER_ID, TEST_GRANTEE_ID] {
            seed_user(&db, user).await;
        }
        seed_folder(&db, "folder-root", None, TEST_OWNER_ID, "Drive").await;
        seed_file(&db, "file-1", "folder-root", TEST_OWNER_ID, "notes.txt").await;
        let owner = Actor::new(TEST_OWNER_ID, false);
        let grantee = Actor::new(TEST_GRANTEE_ID, false);
        let grant = create_grant(
            &db,
            &owner,
            &meta(),
            "file-1",
            &CreateGrantRequest {
                grantee_user_id: TEST_GRANTEE_ID.to_string(),
                role: "viewer".to_string(),
            },
        )
        .await
        .expect("create grant");
        assert_eq!(grant.node_id, "file-1");
        assert_eq!(grant.role, GrantRole::Viewer);
        let page = list_shared_with_me(&db, &grantee, 10, SortOrder::Desc, None)
            .await
            .expect("shared-with-me");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].name, "notes.txt");
        assert_eq!(page.items[0].kind, "file");
        // Revocation removes it immediately.
        revoke_grant(&db, &owner, &meta(), &grant.id)
            .await
            .expect("revoke grant");
        let page = list_shared_with_me(&db, &grantee, 10, SortOrder::Desc, None)
            .await
            .expect("shared-with-me after revoke");
        assert!(page.items.is_empty());
    }

    #[tokio::test]
    async fn folder_grant_covers_the_subtree_and_direct_grant_wins() {
        let db = test_db().await;
        for user in [TEST_OWNER_ID, TEST_GRANTEE_ID] {
            seed_user(&db, user).await;
        }
        seed_folder(&db, "folder-root", None, TEST_OWNER_ID, "Drive").await;
        seed_folder(&db, "folder-a", Some("folder-root"), TEST_OWNER_ID, "A").await;
        seed_folder(&db, "folder-b", Some("folder-a"), TEST_OWNER_ID, "B").await;
        seed_file(&db, "file-deep", "folder-b", TEST_OWNER_ID, "deep.txt").await;
        let owner = Actor::new(TEST_OWNER_ID, false);
        create_grant(
            &db,
            &owner,
            &meta(),
            "folder-a",
            &CreateGrantRequest {
                grantee_user_id: TEST_GRANTEE_ID.to_string(),
                role: "viewer".to_string(),
            },
        )
        .await
        .expect("grant folder");
        // The deep file inherits the viewer role through two levels.
        let role = grant_role_for_file(&db, TEST_GRANTEE_ID, "file-deep")
            .await
            .expect("role lookup");
        assert_eq!(role, Some(GrantRole::Viewer));
        // A direct editor grant on the file wins over the inherited viewer.
        create_grant(
            &db,
            &owner,
            &meta(),
            "file-deep",
            &CreateGrantRequest {
                grantee_user_id: TEST_GRANTEE_ID.to_string(),
                role: "editor".to_string(),
            },
        )
        .await
        .expect("grant file");
        let role = grant_role_for_file(&db, TEST_GRANTEE_ID, "file-deep")
            .await
            .expect("role lookup");
        assert_eq!(role, Some(GrantRole::Editor));
        // A stranger has no role.
        let role = grant_role_for_file(&db, "user-stranger", "file-deep")
            .await
            .expect("role lookup");
        assert_eq!(role, None);
    }

    #[tokio::test]
    async fn create_grant_rejects_self_grants_and_unknown_users() {
        let db = test_db().await;
        for user in [TEST_OWNER_ID, TEST_GRANTEE_ID] {
            seed_user(&db, user).await;
        }
        seed_folder(&db, "folder-root", None, TEST_OWNER_ID, "Drive").await;
        seed_file(&db, "file-1", "folder-root", TEST_OWNER_ID, "notes.txt").await;
        let owner = Actor::new(TEST_OWNER_ID, false);
        let self_grant = create_grant(
            &db,
            &owner,
            &meta(),
            "file-1",
            &CreateGrantRequest {
                grantee_user_id: TEST_OWNER_ID.to_string(),
                role: "viewer".to_string(),
            },
        )
        .await;
        assert!(self_grant.is_err());
        let unknown = create_grant(
            &db,
            &owner,
            &meta(),
            "file-1",
            &CreateGrantRequest {
                grantee_user_id: "user-ghost".to_string(),
                role: "viewer".to_string(),
            },
        )
        .await;
        assert!(unknown.is_err());
        // A non-owner cannot grant.
        let grantee = Actor::new(TEST_GRANTEE_ID, false);
        let foreign = create_grant(
            &db,
            &grantee,
            &meta(),
            "file-1",
            &CreateGrantRequest {
                grantee_user_id: TEST_GRANTEE_2_ID.to_string(),
                role: "viewer".to_string(),
            },
        )
        .await;
        assert!(foreign.is_err());
    }

    #[tokio::test]
    async fn regranting_updates_the_role_instead_of_duplicating() {
        let db = test_db().await;
        for user in [TEST_OWNER_ID, TEST_GRANTEE_ID] {
            seed_user(&db, user).await;
        }
        seed_folder(&db, "folder-root", None, TEST_OWNER_ID, "Drive").await;
        seed_file(&db, "file-1", "folder-root", TEST_OWNER_ID, "notes.txt").await;
        let owner = Actor::new(TEST_OWNER_ID, false);
        let first = create_grant(
            &db,
            &owner,
            &meta(),
            "file-1",
            &CreateGrantRequest {
                grantee_user_id: TEST_GRANTEE_ID.to_string(),
                role: "viewer".to_string(),
            },
        )
        .await
        .expect("first grant");
        let second = create_grant(
            &db,
            &owner,
            &meta(),
            "file-1",
            &CreateGrantRequest {
                grantee_user_id: TEST_GRANTEE_ID.to_string(),
                role: "editor".to_string(),
            },
        )
        .await
        .expect("re-grant");
        assert_eq!(first.id, second.id);
        assert_eq!(second.role, GrantRole::Editor);
        let grants = list_grants_for_node(&db, &owner, "file-1")
            .await
            .expect("list grants");
        assert_eq!(grants.len(), 1);
    }
}
