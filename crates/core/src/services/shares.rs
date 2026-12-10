//! Share links (doc 02 FR-S1–S6; doc 03 §6 step 3.7).
//!
//! Roles (FR-S1): `viewer` (read + download), `editor` (read + upload +
//! edit + delete), `uploader` / file-drop (upload only, no listing).
//! A `hide_download` flag exists on viewer links and is documented as
//! deterrent-only, not DRM: it hides the download affordance in the UI
//! and blocks the role-honouring content endpoint, but anyone who can
//! read the file bytes through another path the link grants (e.g. the
//! preview image itself) already has the content.
//!
//! Tokens are 32 random bytes (hex-encoded on the wire, see
//! [`SHARE_TOKEN_BYTES`]); passwords are argon2 hashes, never stored
//! plaintext (FR-S2, NFR-S1). Expiry is recorded as its own activity
//! event (`share.link_expired`), never a silent row update (FR-S3): a
//! share becomes expired by time alone — `expires_at <= now` — and the
//! sweep in [`expire_due_shares`] emits the event once per link.
//!
//! Preview embed (FR-S4, FR-E6): the server does NOT render HTML here
//! (NFR-C2 forbids server-rendered strings). The embed is the frontend
//! route `/s/{token}` rendered by the Leptos app (Stream 7), backed by
//! `GET /s/{token}/preview`, which returns the share metadata plus the
//! permitted content listing as JSON and honours the link's role exactly
//! (see [`preview_content`]). The content/download endpoint itself is
//! Stream 3's; it must call [`check_download_allowed`] and
//! [`increment_download_count_tx`] — see those functions' docs.

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Row, Sqlite, Transaction};

use crate::audit::{ActivityEvent, ActorKind, Outcome, record as audit_record};
use crate::auth::{generate_token_hex, hash_password, verify_password};
#[cfg(test)]
use crate::config::SHARE_ROLE_DEFAULT;
use crate::config::{
    Config, MILLIS_PER_DAY, MILLIS_PER_SECOND, PAGE_OVERFETCH_ROWS, PAGE_SIZE_DEFAULT,
    PASSWORD_MAX_CHARS, PASSWORD_MIN_CHARS, SHARE_LABEL_MAX_CHARS, SHARE_TOKEN_BYTES,
};
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::types::{Cursor, Id, Page, SortOrder};

use super::{Actor, RequestMeta, file_snapshot, folder_snapshot, require_file_access};

/// One row of the expiry-sweep query: `(id, file_id, folder_id, expires_at)`.
type ExpiringShareRow = (String, Option<String>, Option<String>, Option<i64>);

/// One row of the preview children query: `(id, name, detected_mime, category, size_bytes)`.
type PreviewChildRow = (String, String, Option<String>, String, Option<i64>);

/// Share-link role (FR-S1). The stored string is the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareRole {
    Viewer,
    Editor,
    Uploader,
}

impl ShareRole {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Uploader => "uploader",
        }
    }

    /// Parse a stored or client-supplied string.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "viewer" => Ok(Self::Viewer),
            "editor" => Ok(Self::Editor),
            "uploader" => Ok(Self::Uploader),
            _ => Err(AppError::validation_failed("share.invalid_role")),
        }
    }

    /// Whether the role may read the target's metadata/content.
    pub fn can_read(&self) -> bool {
        !matches!(self, Self::Uploader)
    }

    /// Whether the role may list a shared folder's children.
    /// The uploader / file-drop role explicitly may not (FR-S1).
    pub fn can_list(&self) -> bool {
        !matches!(self, Self::Uploader)
    }

    /// Whether the role may download. A viewer link with
    /// `hide_download` set may not; editors always may; uploaders never
    /// may. `hide_download` is a deterrent, not DRM — see the module docs.
    pub fn can_download(&self, hide_download: bool) -> bool {
        match self {
            Self::Viewer => !hide_download,
            Self::Editor => true,
            Self::Uploader => false,
        }
    }

    /// Whether the role may upload into the target.
    pub fn can_upload(&self) -> bool {
        matches!(self, Self::Editor | Self::Uploader)
    }

    /// Whether the role may edit or delete inside the target.
    pub fn can_edit(&self) -> bool {
        matches!(self, Self::Editor)
    }

    /// All roles, for tests and admin tooling.
    pub fn all() -> [ShareRole; 3] {
        [Self::Viewer, Self::Editor, Self::Uploader]
    }
}

/// One share-link row, as stored (the password hash is deliberately NOT
/// carried here — only whether one is set).
#[derive(Debug, Clone, Serialize)]
pub struct Share {
    pub id: String,
    /// The token is included only in responses to calls that already
    /// possess it (creation, unlock); public metadata never invents one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub file_id: Option<String>,
    pub folder_id: Option<String>,
    pub role: ShareRole,
    pub has_password: bool,
    pub expires_at: Option<i64>,
    pub download_limit: Option<i64>,
    pub download_count: i64,
    pub hide_download: bool,
    pub label: Option<String>,
    pub created_by: String,
    pub revoked_at: Option<i64>,
    pub created_at: i64,
}

impl Share {
    /// Whether the link is past its expiry at `now_ms` (epoch ms).
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.expires_at.is_some_and(|expires| expires <= now_ms)
    }

    /// Whether the link is revoked.
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }

    /// Whether the link is currently usable (not revoked, not expired).
    pub fn is_usable(&self, now_ms: i64) -> bool {
        !self.is_revoked() && !self.is_expired(now_ms)
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ShareRow {
    id: String,
    token: String,
    file_id: Option<String>,
    folder_id: Option<String>,
    role: String,
    password_hash: Option<String>,
    expires_at: Option<i64>,
    download_limit: Option<i64>,
    download_count: i64,
    hide_download: i64,
    label: Option<String>,
    created_by: String,
    revoked_at: Option<i64>,
    created_at: i64,
}

impl ShareRow {
    fn into_share(self, include_token: bool) -> AppResult<Share> {
        Ok(Share {
            id: self.id,
            token: if include_token {
                Some(self.token)
            } else {
                None
            },
            file_id: self.file_id,
            folder_id: self.folder_id,
            role: ShareRole::from_db_value(&self.role)?,
            has_password: self.password_hash.is_some(),
            expires_at: self.expires_at,
            download_limit: self.download_limit,
            download_count: self.download_count,
            hide_download: self.hide_download != 0,
            label: self.label,
            created_by: self.created_by,
            revoked_at: self.revoked_at,
            created_at: self.created_at,
        })
    }
}

/// Client-supplied share creation body (FR-S2).
#[derive(Debug, Clone, Deserialize)]
pub struct CreateShareRequest {
    /// Exactly one of `file_id` / `folder_id` must be set.
    pub file_id: Option<String>,
    pub folder_id: Option<String>,
    /// `viewer` | `editor` | `uploader`.
    pub role: String,
    /// Optional plaintext password; hashed with argon2 before storage.
    /// Never logged, never stored, never returned.
    pub password: Option<String>,
    /// Optional expiry as epoch milliseconds. Absent means the admin
    /// default expiry applies (FR-S5, `share_default_expiry_days`).
    pub expires_at: Option<i64>,
    /// Optional maximum number of downloads through this link.
    pub download_limit: Option<i64>,
    /// Optional human label for the link.
    pub label: Option<String>,
    /// Viewer-only download hiding (deterrent-only, not DRM).
    #[serde(default)]
    pub hide_download: bool,
}

/// Fields a creator or admin may change on an existing link.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateShareRequest {
    pub label: Option<String>,
    pub hide_download: Option<bool>,
    pub expires_at: Option<i64>,
    pub download_limit: Option<i64>,
}

/// Creation response: the share plus the token and public URL, returned
/// exactly once (the token is never returned again afterwards).
#[derive(Debug, Clone, Serialize)]
pub struct CreateShareResponse {
    pub id: String,
    pub token: String,
    pub url: String,
    pub role: ShareRole,
    pub label: Option<String>,
    pub has_password: bool,
    pub expires_at: Option<i64>,
    pub download_limit: Option<i64>,
    pub hide_download: bool,
    pub created_at: i64,
}

/// Public metadata for a share link (FR-E1 `GET /api/v1/shares/{token}`).
/// No password hash, no token beyond the one the caller already holds,
/// no GPS data (decision D6: hidden in shared views by default).
#[derive(Debug, Clone, Serialize)]
pub struct ShareView {
    pub id: String,
    /// The link token itself (the caller already holds it — it is in
    /// the URL — so echoing it back lets the frontend keep one shape
    /// for metadata and unlock responses).
    pub token: String,
    /// The minted session token, set only on the unlock response
    /// (never on public metadata or preview).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
    pub role: ShareRole,
    pub label: Option<String>,
    pub has_password: bool,
    pub expires_at: Option<i64>,
    pub download_limit: Option<i64>,
    pub download_count: i64,
    pub hide_download: bool,
    pub revoked: bool,
    pub expired: bool,
    pub item: ShareItemView,
}

/// The shared target as seen by a link visitor: name and type only.
/// GPS / capture-date metadata is never exposed here (D6).
#[derive(Debug, Clone, Serialize)]
pub struct ShareItemView {
    pub id: String,
    /// `file` or `folder`.
    pub kind: String,
    pub name: String,
    /// Detected MIME type (files only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_mime: Option<String>,
    /// `image` | `audio` | `video` | `other` (files only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

/// A minted share session (FR-S2 unlock flow). The plaintext
/// `session_token` is returned exactly once; only its SHA-256 digest is
/// stored (migration `0013_stream5_share_sessions`).
#[derive(Debug, Clone, Serialize)]
pub struct ShareSession {
    pub session_token: String,
    pub share_id: String,
    pub role: ShareRole,
    pub expires_at: i64,
}

/// A validated share session (server side; the plaintext token is never
/// stored or returned again).
#[derive(Debug, Clone)]
pub struct ValidatedSession {
    pub share_id: String,
    pub role: ShareRole,
    pub expires_at: i64,
}

/// One permitted content entry in a preview listing (FR-S4). Minimal
/// metadata only: no GPS, no capture date, no owner id.
#[derive(Debug, Clone, Serialize)]
pub struct PreviewItem {
    pub id: String,
    pub name: String,
    pub detected_mime: Option<String>,
    pub category: String,
    pub size_bytes: Option<i64>,
}

/// Preview-embed payload (FR-S4, FR-E6): the share metadata plus exactly
/// what the link's role permits, as JSON for the frontend `/s/{token}`
/// route. The server renders no HTML here (NFR-C2).
#[derive(Debug, Clone, Serialize)]
pub struct PreviewView {
    pub share: ShareView,
    pub can_read: bool,
    pub can_download: bool,
    pub can_upload: bool,
    pub can_edit: bool,
    pub can_list: bool,
    /// Folder children, or the single file, when the role permits
    /// listing/reading; empty for the uploader role (no listing, FR-S1).
    pub items: Vec<PreviewItem>,
}

/// SHA-256 hex digest of a session token (storage form, NFR-S6).
fn session_token_hash(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Public share URL for a token, built from the configured public base
/// URL (FR-O2) — never a hardcoded host (NFR-C3).
fn share_url(config: &Config, token: &str) -> String {
    format!("{}/s/{token}", config.public_url.trim_end_matches('/'))
}

/// Validate a creation request's fields (pure rules; DB checks happen in
/// [`create_share`]). Returns the parsed role and the resolved expiry
/// (default expiry applied when the client supplies none, FR-S5).
fn validate_create_request(
    config: &Config,
    req: &CreateShareRequest,
    now_ms: i64,
) -> AppResult<(ShareRole, i64)> {
    let role = ShareRole::from_db_value(&req.role)?;
    let exactly_one_target = req.file_id.is_some() != req.folder_id.is_some();
    if !exactly_one_target {
        return Err(AppError::validation_failed("share.exactly_one_target"));
    }
    if let Some(password) = &req.password {
        let len = password.chars().count();
        if !(PASSWORD_MIN_CHARS..=PASSWORD_MAX_CHARS).contains(&len) {
            return Err(AppError::validation_failed("share.password_invalid"));
        }
    }
    if config.share_require_password_for_editor_links
        && role == ShareRole::Editor
        && req.password.is_none()
    {
        return Err(AppError::validation_failed("share.password_required"));
    }
    if let Some(limit) = req.download_limit
        && limit < 1
    {
        return Err(AppError::validation_failed("share.download_limit_invalid"));
    }
    if let Some(label) = &req.label
        && label.chars().count() > SHARE_LABEL_MAX_CHARS
    {
        return Err(AppError::validation_failed("share.label_too_long"));
    }
    let max_expiry_ms = now_ms + (config.share_max_expiry_days as i64) * MILLIS_PER_DAY;
    let expires_at = match req.expires_at {
        Some(expires_at) => {
            if expires_at <= now_ms {
                return Err(AppError::validation_failed("share.expires_in_past"));
            }
            if expires_at > max_expiry_ms {
                return Err(AppError::validation_failed("share.expires_too_far"));
            }
            expires_at
        }
        // No expiry supplied: the admin default expiry applies (FR-S5).
        None => now_ms + (config.share_default_expiry_days as i64) * MILLIS_PER_DAY,
    };
    Ok((role, expires_at))
}

/// Whether a download through `share` is still allowed at `now_ms`
/// (pure check: usable link + download count below the limit, if any).
/// Stream 3's content endpoint MUST call this before serving bytes.
pub fn check_download_allowed(share: &Share, now_ms: i64) -> AppResult<()> {
    if !share.is_usable(now_ms) {
        return Err(AppError::NotFound);
    }
    if !share.role.can_download(share.hide_download) {
        return Err(AppError::Forbidden);
    }
    if let Some(limit) = share.download_limit
        && share.download_count >= limit
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

/// Increment the download counter inside the caller's transaction.
/// Stream 3 calls this in the same transaction as its `file.downloaded`
/// audit event, so the count and the event commit or roll back together.
pub async fn increment_download_count_tx(
    tx: &mut Transaction<'_, Sqlite>,
    share_id: &str,
) -> AppResult<()> {
    sqlx::query("UPDATE shares SET download_count = download_count + 1 WHERE id = ?")
        .bind(share_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn find_share_row_by_token(db: &Db, token: &str) -> AppResult<Option<ShareRow>> {
    let row: Option<ShareRow> = sqlx::query_as("SELECT * FROM shares WHERE token = ?")
        .bind(token)
        .fetch_optional(db.pool())
        .await?;
    Ok(row)
}

async fn find_share_row_by_id(db: &Db, share_id: &str) -> AppResult<Option<ShareRow>> {
    let row: Option<ShareRow> = sqlx::query_as("SELECT * FROM shares WHERE id = ?")
        .bind(share_id)
        .fetch_optional(db.pool())
        .await?;
    Ok(row)
}

async fn share_item_view(db: &Db, share: &Share) -> AppResult<ShareItemView> {
    if let Some(file_id) = &share.file_id {
        let row: Option<(String, Option<String>, String)> =
            sqlx::query_as("SELECT name, detected_mime, category FROM files WHERE id = ?")
                .bind(file_id)
                .fetch_optional(db.pool())
                .await?;
        let (name, detected_mime, category) =
            row.unwrap_or_else(|| ("".to_string(), None, "other".to_string()));
        return Ok(ShareItemView {
            id: file_id.clone(),
            kind: "file".to_string(),
            name,
            detected_mime,
            category: Some(category),
        });
    }
    let folder_id = share.folder_id.clone().unwrap_or_default();
    let row: Option<String> = sqlx::query_scalar("SELECT name FROM folders WHERE id = ?")
        .bind(&folder_id)
        .fetch_optional(db.pool())
        .await?;
    Ok(ShareItemView {
        id: folder_id,
        kind: "folder".to_string(),
        name: row.unwrap_or_default(),
        detected_mime: None,
        category: None,
    })
}

fn share_to_view(share: &Share, item: ShareItemView, now_ms: i64) -> ShareView {
    ShareView {
        id: share.id.clone(),
        token: share.token.clone().unwrap_or_default(),
        session_token: None,
        role: share.role,
        label: share.label.clone(),
        has_password: share.has_password,
        expires_at: share.expires_at,
        download_limit: share.download_limit,
        download_count: share.download_count,
        hide_download: share.hide_download,
        revoked: share.is_revoked(),
        expired: share.is_expired(now_ms),
        item,
    }
}

/// One of a file's own share links, as listed by its owner
/// (`GET /api/v1/files/{id}/shares`): the share's fields with the token
/// included (the owner created it, so the token is theirs to see).
#[derive(Debug, Clone, Serialize)]
pub struct FileShareItem {
    pub id: String,
    pub token: String,
    pub file_id: Option<String>,
    pub folder_id: Option<String>,
    pub role: ShareRole,
    pub has_password: bool,
    pub expires_at: Option<i64>,
    pub download_limit: Option<i64>,
    pub download_count: i64,
    pub hide_download: bool,
    pub label: Option<String>,
    pub created_at: i64,
}

/// One of the caller's own share links (`GET /api/v1/shares`, Phase 1
/// item 1.8): the share's fields with the token included (the caller
/// created it, so the token is theirs to see), plus the shared item's
/// name and kind. `item_name` is `None` when the shared file or folder
/// has been permanently deleted since the link was created.
#[derive(Debug, Clone, Serialize)]
pub struct OwnShareItem {
    pub id: String,
    pub token: String,
    pub file_id: Option<String>,
    pub folder_id: Option<String>,
    pub item_name: Option<String>,
    /// `"file"` or `"folder"`.
    pub item_kind: String,
    pub role: ShareRole,
    pub has_password: bool,
    pub expires_at: Option<i64>,
    pub download_limit: Option<i64>,
    pub download_count: i64,
    pub hide_download: bool,
    pub label: Option<String>,
    pub created_at: i64,
}

/// List the caller's own share links (Phase 1 item 1.8,
/// `GET /api/v1/shares`), newest first by default. The list is the
/// caller's own links only — even an admin sees only the links they
/// created. Cursor-paginated on `(created_at, id)`.
pub async fn list_shares_for_user(
    db: &Db,
    actor: &Actor,
    page_size: u32,
    order: SortOrder,
    cursor: Option<Cursor>,
) -> AppResult<Page<OwnShareItem>> {
    let fetch = i64::from(page_size) + PAGE_OVERFETCH_ROWS;
    let mut query = sqlx::QueryBuilder::new(
        "SELECT s.*, COALESCE(f.name, fo.name) AS item_name, \
         CASE WHEN s.file_id IS NOT NULL THEN 'file' ELSE 'folder' END AS item_kind \
         FROM shares s \
         LEFT JOIN files f ON f.id = s.file_id \
         LEFT JOIN folders fo ON fo.id = s.folder_id \
         WHERE s.created_by = ",
    );
    query.push_bind(&actor.user_id);
    if let Some(cursor) = &cursor {
        let op = order.keyset_op();
        query.push(" AND (s.created_at ");
        query.push(op);
        query.push(" ");
        query.push_bind(cursor.created_at_ms);
        query.push(" OR (s.created_at = ");
        query.push_bind(cursor.created_at_ms);
        query.push(" AND s.id ");
        query.push(op);
        query.push(" ");
        query.push_bind(&cursor.id);
        query.push("))");
    }
    query.push(" ORDER BY s.created_at ");
    query.push(order.sql());
    query.push(", s.id ");
    query.push(order.sql());
    query.push(" LIMIT ");
    query.push_bind(fetch);
    // Decoded by hand (`FromRow::from_row` for the share columns,
    // `try_get` for the joined name/kind) rather than a flattened
    // struct.
    let raw_rows = query.build().fetch_all(db.pool()).await?;
    let mut items: Vec<OwnShareItem> = Vec::with_capacity(raw_rows.len());
    for row in &raw_rows {
        let share = ShareRow::from_row(row)?.into_share(true)?;
        let item_name: Option<String> = row.try_get("item_name")?;
        let item_kind: String = row.try_get("item_kind")?;
        items.push(OwnShareItem {
            id: share.id,
            token: share.token.unwrap_or_default(),
            file_id: share.file_id,
            folder_id: share.folder_id,
            item_name,
            item_kind,
            role: share.role,
            has_password: share.has_password,
            expires_at: share.expires_at,
            download_limit: share.download_limit,
            download_count: share.download_count,
            hide_download: share.hide_download,
            label: share.label,
            created_at: share.created_at,
        });
    }
    let has_more = items.len() > page_size as usize;
    items.truncate(page_size as usize);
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

/// List the shares on one file that the caller created (owner only).
/// The file must exist and belong to the caller (or the caller is an
/// admin); a share created by someone else is never listed here.
/// Ordered by `created_at` in the requested direction.
pub async fn list_shares_for_file(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    order: SortOrder,
) -> AppResult<Vec<FileShareItem>> {
    require_file_access(db, actor, file_id).await?;
    let mut query = sqlx::QueryBuilder::new("SELECT * FROM shares WHERE file_id = ");
    query.push_bind(file_id);
    query.push(" AND created_by = ");
    query.push_bind(&actor.user_id);
    query.push(" ORDER BY created_at ");
    query.push(order.sql());
    query.push(", id ");
    query.push(order.sql());
    let rows: Vec<ShareRow> = query.build_query_as().fetch_all(db.pool()).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let share = row.into_share(true)?;
        items.push(FileShareItem {
            id: share.id,
            token: share.token.unwrap_or_default(),
            file_id: share.file_id,
            folder_id: share.folder_id,
            role: share.role,
            has_password: share.has_password,
            expires_at: share.expires_at,
            download_limit: share.download_limit,
            download_count: share.download_count,
            hide_download: share.hide_download,
            label: share.label,
            created_at: share.created_at,
        });
    }
    Ok(items)
}

/// Parameters for [`audit_event_for_share`], grouped into one struct
/// so the helper stays within the argument-count lint.
struct ShareAuditEventParams<'a> {
    action: &'a str,
    actor: &'a Actor,
    share: &'a Share,
    file_id: Option<&'a str>,
    file_name: Option<&'a str>,
    file_path: Option<&'a str>,
    details: serde_json::Value,
    meta: &'a RequestMeta,
}

fn audit_event_for_share(params: ShareAuditEventParams<'_>) -> ActivityEvent {
    let ShareAuditEventParams {
        action,
        actor,
        share,
        file_id,
        file_name,
        file_path,
        details,
        meta,
    } = params;
    ActivityEvent {
        actor_id: Some(actor.user_id.clone()),
        actor_kind: ActorKind::User,
        actor_label: None,
        actor_ip: meta.actor_ip.clone(),
        user_agent: meta.user_agent.clone(),
        action: action.to_string(),
        target_type: Some(if share.file_id.is_some() {
            "file".to_string()
        } else {
            "folder".to_string()
        }),
        target_id: Some(share.id.clone()),
        file_id: file_id.map(str::to_string),
        outcome: Outcome::Success,
        file_name_snapshot: file_name.map(str::to_string),
        file_path_snapshot: file_path.map(str::to_string),
        version_id: None,
        details,
        correlation_id: meta.correlation_id.clone(),
    }
}

/// Create a share link (FR-S1, FR-S2, FR-S5). The creator must own the
/// target (or be an admin). The token and URL are returned exactly once.
/// Emits `share.created` in the same transaction as the row (FR-L2).
pub async fn create_share(
    db: &Db,
    config: &Config,
    actor: &Actor,
    req: &CreateShareRequest,
    meta: &RequestMeta,
) -> AppResult<CreateShareResponse> {
    let now_ms = now_epoch_ms();
    let (role, expires_at) = validate_create_request(config, req, now_ms)?;
    let (file_id, folder_id, file_name, file_path) = match (&req.file_id, &req.folder_id) {
        (Some(file_id), None) => {
            require_file_access(db, actor, file_id).await?;
            let snapshot = file_snapshot(db, file_id).await?;
            (Some(file_id.clone()), None, snapshot.0, snapshot.1)
        }
        (None, Some(folder_id)) => {
            match super::folder_owner_id(db, folder_id).await? {
                None => return Err(AppError::NotFound),
                Some(owner_id) => {
                    if !actor.is_admin && owner_id != actor.user_id {
                        return Err(AppError::Forbidden);
                    }
                }
            }
            let snapshot = folder_snapshot(db, folder_id).await?;
            (None, Some(folder_id.clone()), snapshot.0, snapshot.1)
        }
        _ => return Err(AppError::validation_failed("share.exactly_one_target")),
    };
    let password_hash = match &req.password {
        Some(password) => Some(hash_password(password)?),
        None => None,
    };
    let share_id = Id::new().to_string();
    let token = generate_token_hex(SHARE_TOKEN_BYTES);
    let label = req.label.as_ref().map(|label| label.trim().to_string());
    let mut tx = db.pool().begin().await?;
    sqlx::query(
        "INSERT INTO shares (id, token, file_id, folder_id, role, password_hash, \
         expires_at, download_limit, download_count, hide_download, label, created_by, \
         revoked_at, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, NULL, ?)",
    )
    .bind(&share_id)
    .bind(&token)
    .bind(&file_id)
    .bind(&folder_id)
    .bind(role.as_str())
    .bind(&password_hash)
    .bind(expires_at)
    .bind(req.download_limit)
    .bind(i64::from(req.hide_download))
    .bind(&label)
    .bind(&actor.user_id)
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    let share = Share {
        id: share_id.clone(),
        token: None,
        file_id: file_id.clone(),
        folder_id: folder_id.clone(),
        role,
        has_password: password_hash.is_some(),
        expires_at: Some(expires_at),
        download_limit: req.download_limit,
        download_count: 0,
        hide_download: req.hide_download,
        label: label.clone(),
        created_by: actor.user_id.clone(),
        revoked_at: None,
        created_at: now_ms,
    };
    let event = audit_event_for_share(ShareAuditEventParams {
        action: "share.created",
        actor,
        share: &share,
        file_id: file_id.as_deref(),
        file_name: file_name.as_deref(),
        file_path: file_path.as_deref(),
        details: json!({
            "role": role.as_str(),
            "expires_at": expires_at,
            "download_limit": req.download_limit,
            "hide_download": req.hide_download,
            "label": label,
        }),
        meta,
    });
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(CreateShareResponse {
        id: share_id,
        url: share_url(config, &token),
        token,
        role,
        label,
        has_password: password_hash.is_some(),
        expires_at: Some(expires_at),
        download_limit: req.download_limit,
        hide_download: req.hide_download,
        created_at: now_ms,
    })
}

/// Public metadata for a share token (FR-E1). Revoked, expired and
/// unknown tokens all return `NotFound`, so a token cannot be used to
/// probe for a share's existence. The token is echoed back in the view
/// (the caller already holds it — it is in the URL).
pub async fn public_metadata(db: &Db, token: &str) -> AppResult<ShareView> {
    let now_ms = now_epoch_ms();
    let row = find_share_row_by_token(db, token).await?;
    let Some(row) = row else {
        return Err(AppError::NotFound);
    };
    let share = row.into_share(true)?;
    if !share.is_usable(now_ms) {
        return Err(AppError::NotFound);
    }
    let item = share_item_view(db, &share).await?;
    Ok(share_to_view(&share, item, now_ms))
}

/// Look up a share by token without the usability check (for internal
/// callers that need to distinguish revoked/expired, e.g. the sweep).
pub async fn find_share_by_token(db: &Db, token: &str) -> AppResult<Option<Share>> {
    let row = find_share_row_by_token(db, token).await?;
    match row {
        Some(row) => Ok(Some(row.into_share(false)?)),
        None => Ok(None),
    }
}

/// Unlock a password-protected share (FR-S2): verify the password and
/// mint a short-lived share session. A share without a password mints a
/// session without a password check. A wrong password records
/// `system.access_denied` (FR-L2: denied attempts MUST be recorded) and
/// returns `Unauthorized`; the plaintext password is never logged or
/// stored.
pub async fn unlock_share(
    db: &Db,
    config: &Config,
    token: &str,
    password: Option<&str>,
    meta: &RequestMeta,
) -> AppResult<ShareSession> {
    let now_ms = now_epoch_ms();
    let row = find_share_row_by_token(db, token).await?;
    let Some(row) = row else {
        return Err(AppError::NotFound);
    };
    let share = row.clone().into_share(false)?;
    if !share.is_usable(now_ms) {
        return Err(AppError::NotFound);
    }
    if let Some(stored_hash) = &row.password_hash {
        let supplied = password.unwrap_or("");
        let matches = verify_password(stored_hash, supplied)?;
        if !matches {
            // Denied attempt: record it, then refuse (FR-L2).
            let mut tx = db.pool().begin().await?;
            let (file_name, file_path) = match &share.file_id {
                Some(file_id) => file_snapshot(db, file_id).await?,
                None => (None, None),
            };
            let event = ActivityEvent {
                actor_id: None,
                actor_kind: ActorKind::AnonymousLink,
                actor_label: None,
                actor_ip: meta.actor_ip.clone(),
                user_agent: meta.user_agent.clone(),
                action: "system.access_denied".to_string(),
                target_type: Some("share".to_string()),
                target_id: Some(share.id.clone()),
                file_id: share.file_id.clone(),
                outcome: Outcome::Denied,
                file_name_snapshot: file_name,
                file_path_snapshot: file_path,
                version_id: None,
                details: json!({ "reason": "share.wrong_password" }),
                correlation_id: meta.correlation_id.clone(),
            };
            audit_record(&mut tx, &event).await?;
            tx.commit().await?;
            return Err(AppError::Unauthorized);
        }
    }
    let session_token = generate_token_hex(SHARE_TOKEN_BYTES);
    let session_id = Id::new().to_string();
    let session_expires_at =
        now_ms + (config.share_session_lifetime_secs as i64) * MILLIS_PER_SECOND;
    sqlx::query(
        "INSERT INTO share_sessions (id, share_id, session_token_hash, expires_at, created_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&session_id)
    .bind(&share.id)
    .bind(session_token_hash(&session_token))
    .bind(session_expires_at)
    .bind(now_ms)
    .execute(db.pool())
    .await?;
    Ok(ShareSession {
        session_token,
        share_id: share.id,
        role: share.role,
        expires_at: session_expires_at,
    })
}

/// Validate a share session token: the session must exist and be
/// unexpired, and its share must still be usable (not revoked, not
/// expired). The download limit is NOT checked here — it gates
/// downloads only, via [`check_download_allowed`].
pub async fn validate_share_session(
    db: &Db,
    session_token: &str,
) -> AppResult<Option<ValidatedSession>> {
    let now_ms = now_epoch_ms();
    let row: Option<(String, i64)> = sqlx::query_as(
        "SELECT share_id, expires_at FROM share_sessions WHERE session_token_hash = ?",
    )
    .bind(session_token_hash(session_token))
    .fetch_optional(db.pool())
    .await?;
    let Some((share_id, session_expires_at)) = row else {
        return Ok(None);
    };
    if session_expires_at <= now_ms {
        return Ok(None);
    }
    let Some(share_row) = find_share_row_by_id(db, &share_id).await? else {
        return Ok(None);
    };
    let share = share_row.into_share(false)?;
    if !share.is_usable(now_ms) {
        return Ok(None);
    }
    Ok(Some(ValidatedSession {
        share_id,
        role: share.role,
        expires_at: session_expires_at,
    }))
}

/// Revoke a share link instantly (FR-S2). Only the creator or an admin
/// may revoke. Revoking an already-revoked link is a no-op success (and
/// emits no second event). Emits `share.revoked` in the same transaction
/// as the row update.
pub async fn revoke_share(
    db: &Db,
    actor: &Actor,
    share_id: &str,
    meta: &RequestMeta,
) -> AppResult<Share> {
    let row = find_share_row_by_id(db, share_id).await?;
    let Some(row) = row else {
        return Err(AppError::NotFound);
    };
    let share = row.into_share(false)?;
    if !actor.is_admin && share.created_by != actor.user_id {
        return Err(AppError::Forbidden);
    }
    if share.is_revoked() {
        return Ok(share);
    }
    let now_ms = now_epoch_ms();
    let mut tx = db.pool().begin().await?;
    sqlx::query("UPDATE shares SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL")
        .bind(now_ms)
        .bind(share_id)
        .execute(&mut *tx)
        .await?;
    let (file_name, file_path) = match &share.file_id {
        Some(file_id) => file_snapshot(db, file_id).await?,
        None => match &share.folder_id {
            Some(folder_id) => folder_snapshot(db, folder_id).await?,
            None => (None, None),
        },
    };
    let mut revoked = share.clone();
    revoked.revoked_at = Some(now_ms);
    let event = audit_event_for_share(ShareAuditEventParams {
        action: "share.revoked",
        actor,
        share: &revoked,
        file_id: share.file_id.as_deref(),
        file_name: file_name.as_deref(),
        file_path: file_path.as_deref(),
        details: json!({ "role": share.role.as_str() }),
        meta,
    });
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(revoked)
}

/// Update a share link's label, visibility flag, expiry or download
/// limit (creator or admin only). A `hide_download` flip emits
/// `share.visibility_changed` with the old and new values (FR-L2: link
/// visibility change old→new); any change emits `share.changed`.
pub async fn update_share(
    db: &Db,
    config: &Config,
    actor: &Actor,
    share_id: &str,
    req: &UpdateShareRequest,
    meta: &RequestMeta,
) -> AppResult<Share> {
    let now_ms = now_epoch_ms();
    let row = find_share_row_by_id(db, share_id).await?;
    let Some(row) = row else {
        return Err(AppError::NotFound);
    };
    let share = row.into_share(false)?;
    if !actor.is_admin && share.created_by != actor.user_id {
        return Err(AppError::Forbidden);
    }
    if share.is_revoked() {
        return Err(AppError::Conflict);
    }
    if let Some(label) = &req.label
        && label.chars().count() > SHARE_LABEL_MAX_CHARS
    {
        return Err(AppError::validation_failed("share.label_too_long"));
    }
    if let Some(limit) = req.download_limit
        && limit < 1
    {
        return Err(AppError::validation_failed("share.download_limit_invalid"));
    }
    let new_expires_at = match req.expires_at {
        Some(expires_at) => {
            if expires_at <= now_ms {
                return Err(AppError::validation_failed("share.expires_in_past"));
            }
            let max_expiry_ms = now_ms + (config.share_max_expiry_days as i64) * MILLIS_PER_DAY;
            if expires_at > max_expiry_ms {
                return Err(AppError::validation_failed("share.expires_too_far"));
            }
            Some(expires_at)
        }
        None => share.expires_at,
    };
    let new_label = req.label.clone().or(share.label.clone());
    let new_hide_download = req.hide_download.unwrap_or(share.hide_download);
    let new_limit = req.download_limit.or(share.download_limit);
    let mut tx = db.pool().begin().await?;
    sqlx::query(
        "UPDATE shares SET label = ?, hide_download = ?, expires_at = ?, download_limit = ? \
         WHERE id = ?",
    )
    .bind(&new_label)
    .bind(i64::from(new_hide_download))
    .bind(new_expires_at)
    .bind(new_limit)
    .bind(share_id)
    .execute(&mut *tx)
    .await?;
    let (file_name, file_path) = match &share.file_id {
        Some(file_id) => file_snapshot(db, file_id).await?,
        None => match &share.folder_id {
            Some(folder_id) => folder_snapshot(db, folder_id).await?,
            None => (None, None),
        },
    };
    let mut updated = share.clone();
    updated.label = new_label.clone();
    updated.hide_download = new_hide_download;
    updated.expires_at = new_expires_at;
    updated.download_limit = new_limit;
    let changed_event = audit_event_for_share(ShareAuditEventParams {
        action: "share.changed",
        actor,
        share: &updated,
        file_id: share.file_id.as_deref(),
        file_name: file_name.as_deref(),
        file_path: file_path.as_deref(),
        details: json!({
            "label": new_label,
            "hide_download": new_hide_download,
            "expires_at": new_expires_at,
            "download_limit": new_limit,
        }),
        meta,
    });
    audit_record(&mut tx, &changed_event).await?;
    if new_hide_download != share.hide_download {
        let visibility_event = audit_event_for_share(ShareAuditEventParams {
            action: "share.visibility_changed",
            actor,
            share: &updated,
            file_id: share.file_id.as_deref(),
            file_name: file_name.as_deref(),
            file_path: file_path.as_deref(),
            details: json!({
                "hide_download_old": share.hide_download,
                "hide_download_new": new_hide_download,
            }),
            meta,
        });
        audit_record(&mut tx, &visibility_event).await?;
    }
    tx.commit().await?;
    Ok(updated)
}

/// Expiry sweep (FR-S3): for every share past its `expires_at` that has
/// not yet had a `share.link_expired` event, record that event (actor:
/// system). The share row itself is NOT updated — expiry is derived
/// from time, and the event is the record. Returns the ids that were
/// newly expired. Runs as a background job / periodic sweep; the job
/// wiring lives in the coordinator's jobs patch (see snippets).
pub async fn expire_due_shares(db: &Db, meta: &RequestMeta) -> AppResult<Vec<String>> {
    let now_ms = now_epoch_ms();
    let due: Vec<ExpiringShareRow> = sqlx::query_as(
        "SELECT id, file_id, folder_id, expires_at FROM shares \
         WHERE expires_at IS NOT NULL AND expires_at <= ? AND revoked_at IS NULL \
         ORDER BY expires_at ASC",
    )
    .bind(now_ms)
    .fetch_all(db.pool())
    .await?;
    let mut expired: Vec<String> = Vec::new();
    for (share_id, file_id, folder_id, expires_at) in due {
        let already: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_events \
             WHERE event_type = 'share.link_expired' AND target_id = ?",
        )
        .bind(&share_id)
        .fetch_one(db.pool())
        .await?;
        if already > 0 {
            continue;
        }
        let (file_name, file_path) = match (&file_id, &folder_id) {
            (Some(file_id), _) => file_snapshot(db, file_id).await?,
            (None, Some(folder_id)) => folder_snapshot(db, folder_id).await?,
            (None, None) => (None, None),
        };
        let mut tx = db.pool().begin().await?;
        let event = ActivityEvent {
            actor_id: None,
            actor_kind: ActorKind::System,
            actor_label: None,
            actor_ip: meta.actor_ip.clone(),
            user_agent: meta.user_agent.clone(),
            action: "share.link_expired".to_string(),
            target_type: Some("share".to_string()),
            target_id: Some(share_id.clone()),
            file_id: file_id.clone(),
            outcome: Outcome::Success,
            file_name_snapshot: file_name,
            file_path_snapshot: file_path,
            version_id: None,
            details: json!({ "expires_at": expires_at }),
            correlation_id: meta.correlation_id.clone(),
        };
        audit_record(&mut tx, &event).await?;
        tx.commit().await?;
        expired.push(share_id);
    }
    Ok(expired)
}

/// Preview-embed payload (FR-S4): the share metadata plus exactly what
/// the link's role permits. `session_token` is required only when the
/// link has a password; passwordless links are authorised by the token
/// in the path. The uploader role gets no listing and no file metadata
/// beyond the target name.
pub async fn preview_content(
    db: &Db,
    token: &str,
    session_token: Option<&str>,
) -> AppResult<PreviewView> {
    let now_ms = now_epoch_ms();
    let row = find_share_row_by_token(db, token).await?;
    let Some(row) = row else {
        return Err(AppError::NotFound);
    };
    let share = row.clone().into_share(true)?;
    if !share.is_usable(now_ms) {
        return Err(AppError::NotFound);
    }
    if row.password_hash.is_some() {
        let Some(session_token) = session_token else {
            return Err(AppError::Unauthorized);
        };
        let valid = validate_share_session(db, session_token).await?;
        match valid {
            Some(session) if session.share_id == share.id => {}
            _ => return Err(AppError::Unauthorized),
        }
    }
    let item = share_item_view(db, &share).await?;
    let view = share_to_view(&share, item, now_ms);
    let role = share.role;
    let can_download = role.can_download(share.hide_download);
    let mut items: Vec<PreviewItem> = Vec::new();
    if role.can_list() {
        if let Some(file_id) = &share.file_id {
            let entry: Option<(String, Option<String>, String, Option<i64>)> = sqlx::query_as(
                "SELECT f.name, f.detected_mime, f.category, v.size_bytes \
                 FROM files f LEFT JOIN versions v ON v.id = f.current_version_id \
                 WHERE f.id = ? AND f.is_deleted = 0",
            )
            .bind(file_id)
            .fetch_optional(db.pool())
            .await?;
            if let Some((name, detected_mime, category, size_bytes)) = entry {
                items.push(PreviewItem {
                    id: file_id.clone(),
                    name,
                    detected_mime,
                    category,
                    size_bytes,
                });
            }
        } else if let Some(folder_id) = &share.folder_id {
            let children: Vec<PreviewChildRow> = sqlx::query_as(
                "SELECT f.id, f.name, f.detected_mime, f.category, v.size_bytes \
                     FROM files f LEFT JOIN versions v ON v.id = f.current_version_id \
                     WHERE f.folder_id = ? AND f.is_deleted = 0 \
                     ORDER BY f.name ASC LIMIT ?",
            )
            .bind(folder_id)
            .bind(i64::from(PAGE_SIZE_DEFAULT))
            .fetch_all(db.pool())
            .await?;
            for (id, name, detected_mime, category, size_bytes) in children {
                items.push(PreviewItem {
                    id,
                    name,
                    detected_mime,
                    category,
                    size_bytes,
                });
            }
        }
    }
    Ok(PreviewView {
        share: view,
        can_read: role.can_read(),
        can_download,
        can_upload: role.can_upload(),
        can_edit: role.can_edit(),
        can_list: role.can_list(),
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Item 2.9 guard (decision D6): the share-preview item shape
    /// carries no GPS, capture-date or owner fields — if a field is
    /// ever added to `PreviewItem`, this test fails and forces a
    /// deliberate decision instead of a silent leak.
    #[test]
    fn preview_item_shape_carries_no_gps_or_owner_fields() {
        let item = PreviewItem {
            id: "file-1".to_string(),
            name: "photo.jpg".to_string(),
            detected_mime: Some("image/jpeg".to_string()),
            category: "image".to_string(),
            size_bytes: Some(10),
        };
        let value = serde_json::to_value(&item).expect("preview item serializes");
        let object = value.as_object().expect("preview item is an object");
        assert_eq!(object.len(), 5);
        for key in ["id", "name", "detected_mime", "category", "size_bytes"] {
            assert!(object.contains_key(key), "preview item must carry {key}");
        }
    }

    #[test]
    fn role_capability_matrix_matches_fr_s1() {
        assert!(ShareRole::Viewer.can_read());
        assert!(ShareRole::Viewer.can_download(false));
        assert!(!ShareRole::Viewer.can_download(true));
        assert!(!ShareRole::Viewer.can_upload());
        assert!(!ShareRole::Viewer.can_edit());
        assert!(ShareRole::Viewer.can_list());

        assert!(ShareRole::Editor.can_read());
        assert!(ShareRole::Editor.can_download(true));
        assert!(ShareRole::Editor.can_upload());
        assert!(ShareRole::Editor.can_edit());
        assert!(ShareRole::Editor.can_list());

        assert!(!ShareRole::Uploader.can_read());
        assert!(!ShareRole::Uploader.can_list());
        assert!(!ShareRole::Uploader.can_download(false));
        assert!(ShareRole::Uploader.can_upload());
        assert!(!ShareRole::Uploader.can_edit());
    }

    #[test]
    fn roles_round_trip_and_reject_unknown() {
        for role in ShareRole::all() {
            assert_eq!(ShareRole::from_db_value(role.as_str()).expect("role"), role);
        }
        assert!(ShareRole::from_db_value("owner").is_err());
    }

    #[test]
    fn expiry_and_revocation_drive_usability() {
        let now = 1_700_000_000_000_i64;
        let mut share = Share {
            id: "s-1".to_string(),
            token: None,
            file_id: Some("f-1".to_string()),
            folder_id: None,
            role: ShareRole::Viewer,
            has_password: false,
            expires_at: Some(now + MILLIS_PER_DAY),
            download_limit: None,
            download_count: 0,
            hide_download: false,
            label: None,
            created_by: "u-1".to_string(),
            revoked_at: None,
            created_at: now,
        };
        assert!(share.is_usable(now));
        assert!(!share.is_expired(now));
        share.expires_at = Some(now);
        assert!(share.is_expired(now));
        assert!(!share.is_usable(now));
        share.expires_at = None;
        share.revoked_at = Some(now);
        assert!(share.is_revoked());
        assert!(!share.is_usable(now));
    }

    #[test]
    fn download_limit_blocks_at_the_limit() {
        let now = 1_700_000_000_000_i64;
        let mut share = Share {
            id: "s-1".to_string(),
            token: None,
            file_id: Some("f-1".to_string()),
            folder_id: None,
            role: ShareRole::Viewer,
            has_password: false,
            expires_at: None,
            download_limit: Some(2),
            download_count: 1,
            hide_download: false,
            label: None,
            created_by: "u-1".to_string(),
            revoked_at: None,
            created_at: now,
        };
        assert!(check_download_allowed(&share, now).is_ok());
        share.download_count = 2;
        assert!(check_download_allowed(&share, now).is_err());
        share.download_count = 0;
        share.hide_download = true;
        assert!(check_download_allowed(&share, now).is_err());
    }

    #[test]
    fn session_token_hash_is_stable_and_hides_the_token() {
        let first = session_token_hash("test-session-token");
        let second = session_token_hash("test-session-token");
        assert_eq!(first, second);
        assert_eq!(first.len(), SHARE_TOKEN_BYTES * 2);
        assert!(!first.contains("test-session-token"));
        assert_ne!(first, session_token_hash("other-session-token"));
    }

    #[test]
    fn create_validation_rejects_bad_targets_and_passwords() {
        let config = Config::from_map(&std::collections::HashMap::new()).expect("defaults");
        let now = 1_700_000_000_000_i64;
        let base = CreateShareRequest {
            file_id: Some("f-1".to_string()),
            folder_id: None,
            role: SHARE_ROLE_DEFAULT.to_string(),
            password: None,
            expires_at: None,
            download_limit: None,
            label: None,
            hide_download: false,
        };
        // Both targets set.
        let mut req = base.clone();
        req.folder_id = Some("d-1".to_string());
        assert!(validate_create_request(&config, &req, now).is_err());
        // Neither target set.
        let mut req = base.clone();
        req.file_id = None;
        assert!(validate_create_request(&config, &req, now).is_err());
        // Unknown role.
        let mut req = base.clone();
        req.role = "owner".to_string();
        assert!(validate_create_request(&config, &req, now).is_err());
        // Password too short (below PASSWORD_MIN_CHARS).
        let mut req = base.clone();
        req.password = Some("short".to_string());
        assert!(validate_create_request(&config, &req, now).is_err());
        // Expiry in the past.
        let mut req = base.clone();
        req.expires_at = Some(now - MILLIS_PER_DAY);
        assert!(validate_create_request(&config, &req, now).is_err());
        // Download limit below one.
        let mut req = base.clone();
        req.download_limit = Some(0);
        assert!(validate_create_request(&config, &req, now).is_err());
        // Valid request resolves the default expiry (FR-S5).
        let (role, expires_at) =
            validate_create_request(&config, &base, now).expect("valid request");
        assert_eq!(role, ShareRole::Viewer);
        assert_eq!(
            expires_at,
            now + (config.share_default_expiry_days as i64) * MILLIS_PER_DAY
        );
    }
}
