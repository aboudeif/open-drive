//! Stream 5 services: sharing, comments, notifications, activity
//! (doc 02 FR-S1–S6, FR-M1–M8, FR-L1–L11; doc 03 §6 steps 3.7/3.8/3.9).
//! Stream 3 services (added here): files/folders, tus uploads,
//! versioning (doc 02 FR-F1–F10, FR-V1–V6, FR-E1–E2; doc 03 §6 steps
//! 3.3/3.5). Stream 3 reuses the [`Actor`], [`RequestMeta`] and snapshot
//! helpers below rather than duplicating them.
//! Stream 4 services (added here): compression, media (detection,
//! metadata, thumbnails) and the `compress` / `thumbnails` job handlers
//! (doc 02 FR-C1–C15, FR-D2, FR-D4, FR-D6; doc 03 §6 steps 3.6/3.10).
//! Stream 4's classification is stored through Stream 3's
//! `files::apply_classification` (the cross-stream contract), never by
//! a second writer of the same columns.
//!
//! These services own the *read* side of the activity log and the full
//! write side of shares, comments and notifications. The *write* side of
//! the activity log stays in [`crate::audit`]: `audit::record` is the
//! only writer of `activity_events` (FR-L2), and every mutation in this
//! module records its event through it, in the same transaction as the
//! change (NFR-R1). No service here inserts into `activity_events`
//! directly, and no service here ever records a secret, password, token
//! or file content in an event (FR-L8) — only names, IDs and old/new
//! metadata values.

pub mod activity;
pub mod auth_service;
pub mod classifications;
pub mod comments;
pub mod compression;
pub mod dashboard;
pub mod extraction;
pub mod favorites;
pub mod files;
pub mod grants;
pub mod job_handlers;
pub mod media;
pub mod notifications;
pub mod playlists;
pub mod search;
pub mod shares;
pub mod tus;
pub mod versions;
pub mod video;

use crate::config::FILE_PATH_MAX_DEPTH;
use crate::db::Db;
use crate::error::{AppError, AppResult};

/// An authenticated caller, as established by the auth layer (Stream 2).
/// Services never parse credentials themselves; they receive this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    /// The caller's user id.
    pub user_id: String,
    /// Whether the caller is an admin (sees all activity rows, may
    /// moderate any comment, may revoke any share — FR-L6, FR-M4).
    pub is_admin: bool,
}

impl Actor {
    /// Build an actor from an id and an admin flag.
    pub fn new(user_id: &str, is_admin: bool) -> Self {
        Self {
            user_id: user_id.to_string(),
            is_admin,
        }
    }
}

/// Request-scoped metadata carried into audit events (FR-L3): source IP,
/// user agent and the correlation id tying one user action's events
/// together. Built by the HTTP layer from request headers; never
/// client-controlled beyond the headers the proxy already supplies.
#[derive(Debug, Clone, Default)]
pub struct RequestMeta {
    /// Source IP address, if known.
    pub actor_ip: Option<String>,
    /// User agent, if known.
    pub user_agent: Option<String>,
    /// Correlation id for this user action; generated server-side when
    /// the client supplies none.
    pub correlation_id: Option<String>,
}

impl RequestMeta {
    /// Build metadata from explicit parts.
    pub fn new(
        actor_ip: Option<String>,
        user_agent: Option<String>,
        correlation_id: Option<String>,
    ) -> Self {
        Self {
            actor_ip,
            user_agent,
            correlation_id,
        }
    }
}

/// Look up a file's owner id. `Ok(None)` when the file does not exist.
pub async fn file_owner_id(db: &Db, file_id: &str) -> AppResult<Option<String>> {
    let owner: Option<String> =
        sqlx::query_scalar("SELECT owner_id FROM files WHERE id = ? AND is_deleted = 0")
            .bind(file_id)
            .fetch_optional(db.pool())
            .await?;
    Ok(owner)
}

/// Look up a folder's owner id. `Ok(None)` when the folder does not exist.
pub async fn folder_owner_id(db: &Db, folder_id: &str) -> AppResult<Option<String>> {
    let owner: Option<String> = sqlx::query_scalar("SELECT owner_id FROM folders WHERE id = ?")
        .bind(folder_id)
        .fetch_optional(db.pool())
        .await?;
    Ok(owner)
}

/// Whether a user row is an admin.
pub async fn user_is_admin(db: &Db, user_id: &str) -> AppResult<bool> {
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(db.pool())
        .await?;
    Ok(role.as_deref() == Some("admin"))
}

/// The display name of a user, for actor labels and notification text.
/// `None` when the user does not exist.
pub async fn user_display_name(db: &Db, user_id: &str) -> AppResult<Option<String>> {
    let name: Option<String> = sqlx::query_scalar("SELECT display_name FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(db.pool())
        .await?;
    Ok(name)
}

/// Whether `actor` may access `file_id`: the file owner, an admin,
/// or a grantee (FL-20/FL-21 "final look", decision D-02: recipient
/// grants are a real access path now — the FR-S6 deferral is over).
/// Anonymous access exists only through a share link and is checked
/// by the shares service, never here.
pub async fn user_has_file_access(db: &Db, actor: &Actor, file_id: &str) -> AppResult<bool> {
    if actor.is_admin {
        return Ok(true);
    }
    match file_owner_id(db, file_id).await? {
        Some(owner_id) if owner_id == actor.user_id => Ok(true),
        Some(_) => Ok(grants::grant_role_for_file(db, &actor.user_id, file_id)
            .await?
            .is_some()),
        None => Ok(false),
    }
}

/// Whether `actor` may access `folder_id`: the folder owner, an
/// admin, or a grantee (direct grant on the folder or an inherited
/// grant on an ancestor — FL-20/FL-21).
pub async fn user_has_folder_access(db: &Db, actor: &Actor, folder_id: &str) -> AppResult<bool> {
    if actor.is_admin {
        return Ok(true);
    }
    match folder_owner_id(db, folder_id).await? {
        Some(owner_id) if owner_id == actor.user_id => Ok(true),
        Some(_) => Ok(grants::grant_role_for_folder(db, &actor.user_id, folder_id)
            .await?
            .is_some()),
        None => Ok(false),
    }
}

/// Require file access; `NotFound` when the file does not exist,
/// `Forbidden` when it exists but the actor may not access it. The two
/// cases are deliberately distinguished here (unlike public share
/// endpoints, which return `NotFound` for both so a token cannot be used
/// to probe for a file's existence).
///
/// Owner-or-admin ONLY (unchanged by FL-21): this is the gate for
/// ownership operations — creating a link share, compression, and
/// anything that acts *as the owner*. Read paths for grantees use
/// [`require_file_read_access`] instead, so a grant can never be
/// leveraged into an ownership operation.
pub async fn require_file_access(db: &Db, actor: &Actor, file_id: &str) -> AppResult<()> {
    match file_owner_id(db, file_id).await? {
        None => Err(AppError::NotFound),
        Some(owner_id) => {
            if actor.is_admin || owner_id == actor.user_id {
                Ok(())
            } else {
                Err(AppError::Forbidden)
            }
        }
    }
}

/// Require file *read* access (FL-21): the owner, an admin, or a
/// grantee (viewer or editor). `NotFound` when the file does not exist
/// (or is trashed); `Forbidden` when it exists but the actor has no
/// grant on it. Read paths — timeline, comments, thumbnails,
/// downloads, search visibility — use this; ownership operations
/// keep [`require_file_access`].
pub async fn require_file_read_access(db: &Db, actor: &Actor, file_id: &str) -> AppResult<()> {
    match file_owner_id(db, file_id).await? {
        None => Err(AppError::NotFound),
        Some(owner_id) => {
            if actor.is_admin
                || owner_id == actor.user_id
                || grants::grant_role_for_file(db, &actor.user_id, file_id)
                    .await?
                    .is_some()
            {
                Ok(())
            } else {
                Err(AppError::Forbidden)
            }
        }
    }
}

/// Require folder *read* access (FL-21): the owner, an admin, or a
/// grantee (direct or inherited grant). Same `NotFound` / `Forbidden`
/// split as [`require_file_read_access`].
pub async fn require_folder_read_access(db: &Db, actor: &Actor, folder_id: &str) -> AppResult<()> {
    match folder_owner_id(db, folder_id).await? {
        None => Err(AppError::NotFound),
        Some(owner_id) => {
            if actor.is_admin
                || owner_id == actor.user_id
                || grants::grant_role_for_folder(db, &actor.user_id, folder_id)
                    .await?
                    .is_some()
            {
                Ok(())
            } else {
                Err(AppError::Forbidden)
            }
        }
    }
}

/// Name + path snapshot for a file at event time (FR-L3). The path is
/// built by walking the folder tree to the root, capped at
/// [`FILE_PATH_MAX_DEPTH`] levels so a corrupt cycle cannot loop
/// forever. The snapshot is stored on the event so renames and moves
/// never rewrite history.
pub async fn file_snapshot(db: &Db, file_id: &str) -> AppResult<(Option<String>, Option<String>)> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT name, folder_id FROM files WHERE id = ?")
            .bind(file_id)
            .fetch_optional(db.pool())
            .await?;
    let Some((name, folder_id)) = row else {
        return Ok((None, None));
    };
    let mut segments: Vec<String> = vec![name.clone()];
    let mut current: Option<String> = Some(folder_id);
    let mut depth: u32 = 0;
    while let Some(folder) = current {
        if depth >= FILE_PATH_MAX_DEPTH {
            break;
        }
        depth += 1;
        let parent: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT name, parent_id FROM folders WHERE id = ?")
                .bind(&folder)
                .fetch_optional(db.pool())
                .await?;
        match parent {
            Some((folder_name, parent_id)) => {
                segments.push(folder_name);
                current = parent_id;
            }
            None => break,
        }
    }
    segments.reverse();
    let path = segments.join("/");
    Ok((Some(name), Some(path)))
}

/// Name + path snapshot for a folder at event time (same rule as
/// [`file_snapshot`], without the trailing file name).
pub async fn folder_snapshot(
    db: &Db,
    folder_id: &str,
) -> AppResult<(Option<String>, Option<String>)> {
    let row: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT name, parent_id FROM folders WHERE id = ?")
            .bind(folder_id)
            .fetch_optional(db.pool())
            .await?;
    let Some((name, parent_id)) = row else {
        return Ok((None, None));
    };
    let mut segments: Vec<String> = vec![name.clone()];
    let mut current: Option<String> = parent_id;
    let mut depth: u32 = 0;
    while let Some(folder) = current {
        if depth >= FILE_PATH_MAX_DEPTH {
            break;
        }
        depth += 1;
        let parent: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT name, parent_id FROM folders WHERE id = ?")
                .bind(&folder)
                .fetch_optional(db.pool())
                .await?;
        match parent {
            Some((folder_name, parent_id)) => {
                segments.push(folder_name);
                current = parent_id;
            }
            None => break,
        }
    }
    segments.reverse();
    let path = segments.join("/");
    Ok((Some(name), Some(path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actor_new_keeps_id_and_admin_flag() {
        let actor = Actor::new("user-1", true);
        assert_eq!(actor.user_id, "user-1");
        assert!(actor.is_admin);
    }
}
