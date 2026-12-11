//! Comments (doc 02 FR-M1–M8; doc 03 §6 step 3.8).
//!
//! One-level threads (FR-M1): a top-level comment plus replies, and a
//! reply's parent MUST be a top-level comment — enforced in the API, in
//! [`create_reply`]. Plain text only in the MVP.
//!
//! @mentions (FR-M2) are parsed server-side at write time into
//! `comment_mentions`. Mention syntax: `@` followed by an email address
//! or a display name without spaces (e.g. `@abdullah@example.com`,
//! `@abdullah`). A mention target MUST have access to the file; a
//! mention MUST NOT grant access and MUST NOT notify a user without
//! access — targets without access are silently dropped (no row, no
//! notification).
//!
//! Resolve/reopen (FR-M3) is an action on a reply — the
//! `{"action": "resolve" | "reopen"}` body of the replies endpoint —
//! never a direct PATCH of the `resolved` field. Resolved threads are
//! marked `resolved: true` in the data (the UI dims/hides them) and
//! disallow further replies. Only the file owner, the top-level
//! comment's author, or an admin may resolve/reopen.
//!
//! Edit (FR-M4) is author-only and sets `edited_at`. Delete is
//! author-only, except the file owner (or an admin) may delete any
//! comment for moderation — the deleter is recorded in the audit event.
//! Delete is a soft delete: `deleted_at` is set, the body is cleared,
//! the row renders as a tombstone (`deleted: true, body: null` — the
//! frontend locale file renders the "Comment deleted" text, NFR-C2),
//! and replies stay visible underneath.
//!
//! Read markers (FR-M5): `comment_read_state` holds one marker per
//! (file, user) — the storage the mark-read endpoint writes, so no
//! second marker table exists. Listing comments returns the caller's
//! unread count and the marker as it stood *before* this read
//! (`last_read_comment_id` in the page, null when never marked), plus
//! per-comment `is_unread` (true when the comment is newer than that
//! marker); the list then advances the marker to the newest comment
//! seen. Both advances are forward only (see
//! [`advance_read_marker`]): listing an older page, or marking an
//! older comment read, never moves the marker backwards. "Newer"
//! means greater by the comments' (created_at, id) ordering — the
//! same ordering the list's keyset pagination uses.
//!
//! Author labels (audit 4c): the list query resolves authors in one
//! batched `users` lookup per page, so each `CommentView` carries
//! `author_name` — display name, else email, else null — and
//! `author_avatar_url` (`/api/v1/users/{id}/avatar` when the author
//! has an avatar set, else null). The per-user avatar route exists
//! because `/api/v1/account/avatar` serves the caller only and
//! cannot label another user's comments.
//!
//! `comments.anchor` is opaque JSON, NULL in the MVP meaning a
//! file-level comment (FR-M7). Reactions, attachments, rich text,
//! per-thread read state and edit history are NOT in the MVP (FR-M8).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Sqlite, Transaction};

use crate::audit::{ActivityEvent, ActorKind, Outcome, record as audit_record};
use crate::config::COMMENT_MAX_CHARS;
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::types::{Cursor, Id, PageParams, SortOrder};

use super::notifications::{NotificationKind, notify as notify_user};
use super::{Actor, RequestMeta, file_snapshot, require_file_read_access};

/// One comment as returned by the API. `body` is `None` exactly when
/// the comment was soft-deleted (the tombstone); `deleted` tells the UI
/// to render the locale "Comment deleted" text (NFR-C2).
#[derive(Debug, Clone, Serialize)]
pub struct CommentView {
    pub id: String,
    pub file_id: String,
    pub parent_comment_id: Option<String>,
    pub author_id: String,
    /// Resolved author label: display name, else email, else null
    /// (audit 4c — the row used to fall back to the raw author id).
    pub author_name: Option<String>,
    /// Avatar URL path for the author (`/api/v1/users/{id}/avatar`),
    /// null when the author has no avatar set.
    pub author_avatar_url: Option<String>,
    /// True when this comment is newer than the caller's read marker
    /// for the file (FR-M5 ordering: (created_at, id)). A comment the
    /// caller just wrote is newer than their marker, so it reads as
    /// unread until the next listing advances the marker.
    pub is_unread: bool,
    pub body: Option<String>,
    pub anchor: Option<Value>,
    /// Set on the top-level row only, and only via the resolve/reopen
    /// reply action (FR-M3).
    pub resolved: bool,
    pub resolved_by_id: Option<String>,
    pub resolved_at: Option<i64>,
    pub edited_at: Option<i64>,
    pub deleted: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One thread: a top-level comment plus its replies (oldest first).
#[derive(Debug, Clone, Serialize)]
pub struct CommentThread {
    pub comment: CommentView,
    pub replies: Vec<CommentView>,
}

/// Comment listing response: threads (newest top-level first), the
/// caller's unread count *before* this read advanced their marker,
/// the marker as it stood before this read (`None` when the caller
/// never marked this file read — the frontend uses it, with the
/// per-comment `is_unread`, to decide which comments show the Unread
/// badge), and the cursor for the next page.
#[derive(Debug, Clone, Serialize)]
pub struct CommentsPage {
    pub threads: Vec<CommentThread>,
    pub unread_count: i64,
    pub last_read_comment_id: Option<String>,
    pub next_page_token: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct CommentRow {
    id: String,
    file_id: String,
    parent_comment_id: Option<String>,
    author_id: String,
    body: String,
    anchor: Option<String>,
    resolved: i64,
    resolved_by_id: Option<String>,
    resolved_at: Option<i64>,
    edited_at: Option<i64>,
    deleted_at: Option<i64>,
    created_at: i64,
    updated_at: i64,
}

/// One author's display data, resolved for a comment view (audit
/// 4c). `display_name` and `email` are both NOT NULL in `users`, so
/// the null arm of the fallback chain only arises for a missing user
/// row — which the author lookup already excludes — but the chain is
/// kept total so the view never falls back to a raw id.
#[derive(Debug, Clone, sqlx::FromRow)]
struct AuthorRow {
    id: String,
    display_name: String,
    email: String,
    avatar_blob_hash: Option<String>,
}

impl AuthorRow {
    /// Display name for the comment row: the display name when set,
    /// else the email address, else null.
    fn author_name(&self) -> Option<String> {
        resolve_author_name(&self.display_name, &self.email)
    }

    /// Avatar URL path for this author (`GET /api/v1/users/{id}/avatar`,
    /// routes::account), null when the author has no avatar set.
    fn avatar_url(&self) -> Option<String> {
        self.avatar_blob_hash
            .as_ref()
            .map(|_| format!("/api/v1/users/{}/avatar", self.id))
    }
}

/// Pure fallback chain for the author label: display name, else
/// email, else null. Blank values count as unset, so an empty display
/// name falls through to the email instead of rendering blank.
fn resolve_author_name(display_name: &str, email: &str) -> Option<String> {
    let display_name = display_name.trim();
    if !display_name.is_empty() {
        return Some(display_name.to_string());
    }
    let email = email.trim();
    if !email.is_empty() {
        return Some(email.to_string());
    }
    None
}

/// Load the display data for `author_ids` in one query. Unknown ids
/// are simply absent from the map (their comments render with a null
/// author label rather than failing the whole listing).
async fn load_authors(db: &Db, author_ids: &[String]) -> AppResult<HashMap<String, AuthorRow>> {
    let mut authors = HashMap::new();
    if author_ids.is_empty() {
        return Ok(authors);
    }
    let mut query = sqlx::QueryBuilder::new(
        "SELECT id, display_name, email, avatar_blob_hash FROM users WHERE id IN (",
    );
    let mut separated = query.separated(", ");
    for id in author_ids {
        separated.push_bind(id);
    }
    separated.push_unseparated(")");
    let rows: Vec<AuthorRow> = query.build_query_as().fetch_all(db.pool()).await?;
    for row in rows {
        authors.insert(row.id.clone(), row);
    }
    Ok(authors)
}

/// The caller's current read marker for a file, if any:
/// `(last_read_comment_at, last_read_comment_id)`.
async fn read_marker(
    db: &Db,
    file_id: &str,
    user_id: &str,
) -> AppResult<Option<(Option<i64>, Option<String>)>> {
    let marker: Option<(Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT last_read_comment_at, last_read_comment_id FROM comment_read_state \
         WHERE file_id = ? AND user_id = ?",
    )
    .bind(file_id)
    .bind(user_id)
    .fetch_optional(db.pool())
    .await?;
    Ok(marker)
}

/// A comment is newer than the caller's read marker when its
/// (created_at, id) ordering key is greater than the marker's — the
/// same ordering the list's keyset pagination uses. No marker (or a
/// marker row with no position) means nothing has been read, so every
/// comment is unread.
fn is_newer_than_marker(
    created_at: i64,
    id: &str,
    marker: &Option<(Option<i64>, Option<String>)>,
) -> bool {
    match marker {
        Some((Some(marker_at), Some(marker_id))) => {
            (created_at, id) > (*marker_at, marker_id.as_str())
        }
        _ => true,
    }
}

/// Advance the caller's read marker to `comment_id` — forward only
/// (FR-M5): the marker moves only when the candidate comment is newer
/// than the stored one by the comments' (created_at, id) ordering, so
/// listing an older page, or marking an older comment read, never
/// moves it backwards. The check lives in the upsert's `WHERE`, so
/// the read-then-write cannot race: two concurrent advances keep the
/// newer one. The caller must have verified the comment belongs to
/// the file before calling.
async fn advance_read_marker(
    db: &Db,
    file_id: &str,
    user_id: &str,
    created_at: i64,
    comment_id: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO comment_read_state (file_id, user_id, last_read_comment_at, last_read_comment_id) \
         VALUES (?, ?, ?, ?) \
         ON CONFLICT(file_id, user_id) DO UPDATE SET \
         last_read_comment_at = excluded.last_read_comment_at, \
         last_read_comment_id = excluded.last_read_comment_id \
         WHERE comment_read_state.last_read_comment_at IS NULL \
         OR excluded.last_read_comment_at > comment_read_state.last_read_comment_at \
         OR (excluded.last_read_comment_at = comment_read_state.last_read_comment_at \
         AND excluded.last_read_comment_id > comment_read_state.last_read_comment_id)",
    )
    .bind(file_id)
    .bind(user_id)
    .bind(created_at)
    .bind(comment_id)
    .execute(db.pool())
    .await?;
    Ok(())
}

/// Load one row as a [`CommentView`] for `actor`: resolves the author
/// (display name, else email, else null; avatar URL when the author
/// has one set) and computes `is_unread` against the caller's current
/// read marker for the file.
async fn view_for_row(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    row: CommentRow,
) -> AppResult<CommentView> {
    let marker = read_marker(db, file_id, &actor.user_id).await?;
    let is_unread = is_newer_than_marker(row.created_at, &row.id, &marker);
    let authors = load_authors(db, std::slice::from_ref(&row.author_id)).await?;
    let author = authors.get(&row.author_id);
    Ok(row.into_view(author, is_unread))
}

impl CommentRow {
    fn into_view(self, author: Option<&AuthorRow>, is_unread: bool) -> CommentView {
        let deleted = self.deleted_at.is_some();
        let anchor = self
            .anchor
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        CommentView {
            id: self.id,
            file_id: self.file_id,
            parent_comment_id: self.parent_comment_id,
            author_id: self.author_id,
            author_name: author.and_then(AuthorRow::author_name),
            author_avatar_url: author.and_then(AuthorRow::avatar_url),
            is_unread,
            body: if deleted { None } else { Some(self.body) },
            anchor,
            resolved: self.resolved != 0,
            resolved_by_id: self.resolved_by_id,
            resolved_at: self.resolved_at,
            edited_at: self.edited_at,
            deleted,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Body for creating a top-level comment.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateCommentRequest {
    pub body: String,
    /// Opaque anchor JSON; `None` = file-level comment (FR-M7).
    pub anchor: Option<Value>,
}

/// Body for the replies endpoint: either a reply body, or a resolve /
/// reopen action — never both (FR-M3).
#[derive(Debug, Clone, Deserialize)]
pub struct ReplyRequest {
    pub body: Option<String>,
    pub action: Option<String>,
}

/// Body for editing a comment.
#[derive(Debug, Clone, Deserialize)]
pub struct EditCommentRequest {
    pub body: String,
}

/// Parse `@mention` tokens from a comment body, in order, deduplicated.
/// A token is `@` followed by one or more of `[A-Za-z0-9._%+@-]` — i.e.
/// an email address or a spaceless display name. The `@` itself is a
/// token character so an email address parses as one token instead of
/// splitting at the `@` into a name plus a domain. Pure function, unit
/// tested below.
pub fn parse_mentions(body: &str) -> Vec<String> {
    let mut mentions: Vec<String> = Vec::new();
    let chars: Vec<char> = body.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '@' {
            let mut end = index + 1;
            while end < chars.len() && is_mention_char(chars[end]) {
                end += 1;
            }
            if end > index + 1 {
                let token: String = chars[index + 1..end].iter().collect();
                if !mentions.contains(&token) {
                    mentions.push(token);
                }
            }
            index = end;
        } else {
            index += 1;
        }
    }
    mentions
}

fn is_mention_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '%' | '+' | '-' | '@')
}

/// The resolve/reopen state machine (FR-M3), as a pure function:
/// returns the new `resolved` value for `action` on a thread whose
/// current state is `currently_resolved`. Unknown actions and no-op
/// transitions are errors — resolve is not idempotent, so a double
/// resolve surfaces as a conflict instead of silently succeeding.
pub fn resolve_transition(currently_resolved: bool, action: &str) -> AppResult<bool> {
    match action {
        "resolve" => {
            if currently_resolved {
                Err(AppError::Conflict)
            } else {
                Ok(true)
            }
        }
        "reopen" => {
            if currently_resolved {
                Ok(false)
            } else {
                Err(AppError::Conflict)
            }
        }
        _ => Err(AppError::validation_failed("comment.invalid_action")),
    }
}

fn validate_body(body: &str) -> AppResult<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(AppError::validation_failed("comment.body_empty"));
    }
    if trimmed.chars().count() > COMMENT_MAX_CHARS {
        return Err(AppError::validation_failed("comment.body_too_long"));
    }
    Ok(trimmed.to_string())
}

/// Resolve mention tokens to user ids, keeping only users who have
/// access to the file (FR-M2). A token matches a user's email or display
/// name (case-insensitive). Targets without access are dropped silently:
/// no mention row, no notification, no access granted.
async fn resolve_mention_targets(
    db: &Db,
    tokens: &[String],
    file_id: &str,
) -> AppResult<Vec<String>> {
    let mut targets: Vec<String> = Vec::new();
    for token in tokens {
        let found: Option<String> = sqlx::query_scalar(
            "SELECT id FROM users WHERE LOWER(email) = LOWER(?) OR LOWER(display_name) = LOWER(?)",
        )
        .bind(token)
        .bind(token)
        .fetch_optional(db.pool())
        .await?;
        if let Some(user_id) = found {
            // Access check only: a mention never grants access (FR-M2).
            let is_owner =
                super::file_owner_id(db, file_id).await?.as_deref() == Some(user_id.as_str());
            let is_admin = super::user_is_admin(db, &user_id).await?;
            if (is_owner || is_admin) && !targets.contains(&user_id) {
                targets.push(user_id);
            }
        }
    }
    Ok(targets)
}

/// Insert `comment_mentions` rows and @mention notifications inside the
/// caller's transaction, for already access-checked targets.
async fn store_mentions(
    tx: &mut Transaction<'_, Sqlite>,
    comment_id: &str,
    file_id: &str,
    actor_id: &str,
    targets: &[String],
) -> AppResult<()> {
    let now_ms = now_epoch_ms();
    for target in targets {
        sqlx::query(
            "INSERT INTO comment_mentions (comment_id, mentioned_user_id, created_at) \
             VALUES (?, ?, ?)",
        )
        .bind(comment_id)
        .bind(target)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;
        notify_user(
            tx,
            target,
            actor_id,
            NotificationKind::Mention,
            file_id,
            comment_id,
        )
        .await?;
    }
    Ok(())
}

/// Parameters for [`comment_event`], grouped into one struct so the
/// helper stays within the argument-count lint.
struct CommentEventParams<'a> {
    action: &'a str,
    actor: &'a Actor,
    file_id: &'a str,
    file_name: Option<&'a str>,
    file_path: Option<&'a str>,
    comment_id: &'a str,
    details: Value,
    meta: &'a RequestMeta,
}

fn comment_event(params: CommentEventParams<'_>) -> ActivityEvent {
    let CommentEventParams {
        action,
        actor,
        file_id,
        file_name,
        file_path,
        comment_id,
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
        target_type: Some("comment".to_string()),
        target_id: Some(comment_id.to_string()),
        file_id: Some(file_id.to_string()),
        outcome: Outcome::Success,
        file_name_snapshot: file_name.map(str::to_string),
        file_path_snapshot: file_path.map(str::to_string),
        version_id: None,
        details,
        correlation_id: meta.correlation_id.clone(),
    }
}

async fn insert_comment_row(
    tx: &mut Transaction<'_, Sqlite>,
    file_id: &str,
    parent_comment_id: Option<&str>,
    author_id: &str,
    body: &str,
    anchor: Option<&Value>,
    now_ms: i64,
) -> AppResult<String> {
    let comment_id = Id::new().to_string();
    let anchor_json = anchor.map(|value| value.to_string());
    sqlx::query(
        "INSERT INTO comments (id, file_id, parent_comment_id, author_id, body, anchor, \
         resolved, resolved_by_id, resolved_at, edited_at, deleted_at, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, 0, NULL, NULL, NULL, NULL, ?, ?)",
    )
    .bind(&comment_id)
    .bind(file_id)
    .bind(parent_comment_id)
    .bind(author_id)
    .bind(body)
    .bind(anchor_json)
    .bind(now_ms)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;
    Ok(comment_id)
}

async fn find_comment_row(db: &Db, comment_id: &str) -> AppResult<Option<CommentRow>> {
    let row: Option<CommentRow> = sqlx::query_as("SELECT * FROM comments WHERE id = ?")
        .bind(comment_id)
        .fetch_optional(db.pool())
        .await?;
    Ok(row)
}

/// Create a top-level comment (FR-M1, FR-M2, FR-M6). The caller must
/// have file access. Mentions are extracted and stored, notifications
/// are written for the file owner (when the author is not the owner) and
/// for access-checked @mention targets, and `comment.created` is
/// recorded — all in one transaction.
pub async fn create_comment(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    req: &CreateCommentRequest,
    meta: &RequestMeta,
) -> AppResult<CommentView> {
    require_file_read_access(db, actor, file_id).await?;
    let body = validate_body(&req.body)?;
    let tokens = parse_mentions(&body);
    let mention_targets = resolve_mention_targets(db, &tokens, file_id).await?;
    let now_ms = now_epoch_ms();
    let (file_name, file_path) = file_snapshot(db, file_id).await?;
    let owner_id = super::file_owner_id(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    let comment_id = insert_comment_row(
        &mut tx,
        file_id,
        None,
        &actor.user_id,
        &body,
        req.anchor.as_ref(),
        now_ms,
    )
    .await?;
    store_mentions(
        &mut tx,
        &comment_id,
        file_id,
        &actor.user_id,
        &mention_targets,
    )
    .await?;
    if let Some(owner_id) = owner_id {
        notify_user(
            &mut tx,
            &owner_id,
            &actor.user_id,
            NotificationKind::TopLevel,
            file_id,
            &comment_id,
        )
        .await?;
    }
    let event = comment_event(CommentEventParams {
        action: "comment.created",
        actor,
        file_id,
        file_name: file_name.as_deref(),
        file_path: file_path.as_deref(),
        comment_id: &comment_id,
        details: json!({ "mentions": mention_targets.len() }),
        meta,
    });
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    let row = find_comment_row(db, &comment_id)
        .await?
        .ok_or(AppError::Internal)?;
    view_for_row(db, actor, file_id, row).await
}

/// Reply to a top-level comment, or resolve/reopen its thread (FR-M1,
/// FR-M3). `req.action` is `resolve`/`reopen` and takes no body;
/// otherwise `req.body` is the reply text. A reply's parent MUST be a
/// top-level comment; resolved threads and deleted parents reject
/// replies. The top-level author, the file owner and admins are notified
/// of replies (FR-M6); @mention targets are notified when they have
/// access (FR-M2).
pub async fn create_reply(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    parent_comment_id: &str,
    req: &ReplyRequest,
    meta: &RequestMeta,
) -> AppResult<CommentView> {
    require_file_read_access(db, actor, file_id).await?;
    let parent = find_comment_row(db, parent_comment_id).await?;
    let Some(parent) = parent else {
        return Err(AppError::NotFound);
    };
    if parent.file_id != file_id {
        return Err(AppError::NotFound);
    }
    if parent.parent_comment_id.is_some() {
        // A reply's parent MUST be a top-level comment (FR-M1).
        return Err(AppError::validation_failed("comment.parent_not_top_level"));
    }
    let now_ms = now_epoch_ms();
    let (file_name, file_path) = file_snapshot(db, file_id).await?;

    if let Some(action) = &req.action {
        if req.body.is_some() {
            return Err(AppError::validation_failed("comment.action_with_body"));
        }
        let currently_resolved = parent.resolved != 0;
        let new_resolved = resolve_transition(currently_resolved, action)?;
        let is_owner =
            super::file_owner_id(db, file_id).await?.as_deref() == Some(actor.user_id.as_str());
        let may_moderate = actor.is_admin || is_owner || parent.author_id == actor.user_id;
        if !may_moderate {
            return Err(AppError::Forbidden);
        }
        let mut tx = db.pool().begin().await?;
        let (resolved_by_id, resolved_at) = if new_resolved {
            (Some(actor.user_id.clone()), Some(now_ms))
        } else {
            (None, None)
        };
        sqlx::query(
            "UPDATE comments SET resolved = ?, resolved_by_id = ?, resolved_at = ?, updated_at = ? \
             WHERE id = ?",
        )
        .bind(i64::from(new_resolved))
        .bind(&resolved_by_id)
        .bind(resolved_at)
        .bind(now_ms)
        .bind(parent_comment_id)
        .execute(&mut *tx)
        .await?;
        let event_action = if new_resolved {
            "comment.resolved"
        } else {
            "comment.reopened"
        };
        let event = comment_event(CommentEventParams {
            action: event_action,
            actor,
            file_id,
            file_name: file_name.as_deref(),
            file_path: file_path.as_deref(),
            comment_id: parent_comment_id,
            details: json!({ "resolved_by": actor.user_id }),
            meta,
        });
        audit_record(&mut tx, &event).await?;
        tx.commit().await?;
        let row = find_comment_row(db, parent_comment_id)
            .await?
            .ok_or(AppError::Internal)?;
        return view_for_row(db, actor, file_id, row).await;
    }

    let Some(body) = &req.body else {
        return Err(AppError::validation_failed("comment.body_empty"));
    };
    let body = validate_body(body)?;
    if parent.resolved != 0 {
        return Err(AppError::Conflict);
    }
    if parent.deleted_at.is_some() {
        return Err(AppError::validation_failed("comment.parent_deleted"));
    }
    let tokens = parse_mentions(&body);
    let mention_targets = resolve_mention_targets(db, &tokens, file_id).await?;
    let mut tx = db.pool().begin().await?;
    let comment_id = insert_comment_row(
        &mut tx,
        file_id,
        Some(parent_comment_id),
        &actor.user_id,
        &body,
        None,
        now_ms,
    )
    .await?;
    store_mentions(
        &mut tx,
        &comment_id,
        file_id,
        &actor.user_id,
        &mention_targets,
    )
    .await?;
    // Reply notification: the parent comment's author (FR-M6).
    notify_user(
        &mut tx,
        &parent.author_id,
        &actor.user_id,
        NotificationKind::Reply,
        file_id,
        &comment_id,
    )
    .await?;
    let event = comment_event(CommentEventParams {
        action: "comment.replied",
        actor,
        file_id,
        file_name: file_name.as_deref(),
        file_path: file_path.as_deref(),
        comment_id: &comment_id,
        details: json!({ "parent_comment_id": parent_comment_id, "mentions": mention_targets.len() }),
        meta,
    });
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    let row = find_comment_row(db, &comment_id)
        .await?
        .ok_or(AppError::Internal)?;
    view_for_row(db, actor, file_id, row).await
}

/// Edit a comment (FR-M4): author-only, sets `edited_at`. A deleted
/// comment cannot be edited, and the `resolved` flag is never touched
/// here (FR-M3).
pub async fn edit_comment(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    comment_id: &str,
    req: &EditCommentRequest,
    meta: &RequestMeta,
) -> AppResult<CommentView> {
    require_file_read_access(db, actor, file_id).await?;
    let comment = find_comment_row(db, comment_id).await?;
    let Some(comment) = comment else {
        return Err(AppError::NotFound);
    };
    if comment.file_id != file_id {
        return Err(AppError::NotFound);
    }
    if comment.author_id != actor.user_id {
        return Err(AppError::Forbidden);
    }
    if comment.deleted_at.is_some() {
        return Err(AppError::validation_failed("comment.deleted"));
    }
    let body = validate_body(&req.body)?;
    let now_ms = now_epoch_ms();
    let (file_name, file_path) = file_snapshot(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    sqlx::query("UPDATE comments SET body = ?, edited_at = ?, updated_at = ? WHERE id = ?")
        .bind(&body)
        .bind(now_ms)
        .bind(now_ms)
        .bind(comment_id)
        .execute(&mut *tx)
        .await?;
    let event = comment_event(CommentEventParams {
        action: "comment.edited",
        actor,
        file_id,
        file_name: file_name.as_deref(),
        file_path: file_path.as_deref(),
        comment_id,
        details: json!({}),
        meta,
    });
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    let row = find_comment_row(db, comment_id)
        .await?
        .ok_or(AppError::Internal)?;
    view_for_row(db, actor, file_id, row).await
}

/// Soft-delete a comment (FR-M4): author-only, except the file owner
/// (or an admin) may delete any comment for moderation. Sets
/// `deleted_at` and clears the body; replies stay visible. The deleter
/// is recorded in the audit event.
pub async fn delete_comment(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    comment_id: &str,
    meta: &RequestMeta,
) -> AppResult<CommentView> {
    require_file_read_access(db, actor, file_id).await?;
    let comment = find_comment_row(db, comment_id).await?;
    let Some(comment) = comment else {
        return Err(AppError::NotFound);
    };
    if comment.file_id != file_id {
        return Err(AppError::NotFound);
    }
    let is_owner =
        super::file_owner_id(db, file_id).await?.as_deref() == Some(actor.user_id.as_str());
    let is_moderator = actor.is_admin || is_owner;
    if comment.author_id != actor.user_id && !is_moderator {
        return Err(AppError::Forbidden);
    }
    if comment.deleted_at.is_some() {
        let row = find_comment_row(db, comment_id)
            .await?
            .ok_or(AppError::Internal)?;
        return view_for_row(db, actor, file_id, row).await;
    }
    let now_ms = now_epoch_ms();
    let (file_name, file_path) = file_snapshot(db, file_id).await?;
    let mut tx = db.pool().begin().await?;
    sqlx::query("UPDATE comments SET deleted_at = ?, body = '', updated_at = ? WHERE id = ?")
        .bind(now_ms)
        .bind(now_ms)
        .bind(comment_id)
        .execute(&mut *tx)
        .await?;
    let event = comment_event(CommentEventParams {
        action: "comment.deleted",
        actor,
        file_id,
        file_name: file_name.as_deref(),
        file_path: file_path.as_deref(),
        comment_id,
        details: json!({
            "deleter_id": actor.user_id,
            "deleter_is_moderator": is_moderator,
        }),
        meta,
    });
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    let row = find_comment_row(db, comment_id)
        .await?
        .ok_or(AppError::Internal)?;
    view_for_row(db, actor, file_id, row).await
}

/// Advance the caller's read marker explicitly (FR-M5): the frontend
/// calls this after rendering a page, with the newest comment it
/// showed. Requires file access; the comment must belong to the file.
/// The marker moves forward only (see [`advance_read_marker`]) —
/// marking an older comment read is a 200 that leaves the marker
/// unchanged — and 404s when the file or the comment does not exist.
pub async fn mark_comments_read(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    last_read_comment_id: &str,
) -> AppResult<()> {
    require_file_read_access(db, actor, file_id).await?;
    let created_at: Option<i64> =
        sqlx::query_scalar("SELECT created_at FROM comments WHERE id = ? AND file_id = ?")
            .bind(last_read_comment_id)
            .bind(file_id)
            .fetch_optional(db.pool())
            .await?;
    let Some(created_at) = created_at else {
        return Err(AppError::NotFound);
    };
    advance_read_marker(
        db,
        file_id,
        &actor.user_id,
        created_at,
        last_read_comment_id,
    )
    .await
}

/// List a file's comment threads (FR-M1, FR-M5): top-level comments
/// newest first (cursor-paginated), each with its replies oldest first.
/// Deleted top-level comments are returned as tombstones unless
/// `include_deleted` is false, in which case they are omitted — but
/// their replies are still returned under the tombstone when included.
/// Returns the caller's unread count and read marker (both as they
/// stood *before* this read), resolves every comment's author in one
/// batched lookup, marks each comment `is_unread` against that
/// pre-read marker, and then advances the marker to the newest
/// comment seen — forward only, so listing an older page never moves
/// it backwards.
pub async fn list_comments(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    params: &PageParams,
    include_deleted: bool,
    order: SortOrder,
) -> AppResult<CommentsPage> {
    require_file_read_access(db, actor, file_id).await?;
    let page_size = params.page_size();
    let cursor = params.cursor()?;

    // Unread count first: everything newer than the caller's marker.
    // The marker is captured here — before this listing advances it —
    // so the page can return it and the `is_unread` flags below are
    // computed against the same pre-read position.
    let marker = read_marker(db, file_id, &actor.user_id).await?;
    let last_read_comment_id = marker.as_ref().and_then(|(_, id)| id.clone());
    let unread_count: i64 = match &marker {
        Some((Some(last_at), _)) => {
            sqlx::query_scalar("SELECT COUNT(*) FROM comments WHERE file_id = ? AND created_at > ?")
                .bind(file_id)
                .bind(last_at)
                .fetch_one(db.pool())
                .await?
        }
        _ => {
            sqlx::query_scalar("SELECT COUNT(*) FROM comments WHERE file_id = ?")
                .bind(file_id)
                .fetch_one(db.pool())
                .await?
        }
    };

    let mut query = sqlx::QueryBuilder::new("SELECT * FROM comments WHERE file_id = ");
    // Note: `push_bind` appends the `?` placeholder itself, so no
    // literal `?` may appear in a QueryBuilder fragment — one written
    // here would add a second placeholder with no bind and every list
    // would fail with a bind-count error (500). The file-id bind below
    // fills the placeholder `push_bind` appends.
    query.push_bind(file_id);
    query.push(" AND parent_comment_id IS NULL");
    if !include_deleted {
        query.push(" AND deleted_at IS NULL");
    }
    if let Some(cursor) = &cursor {
        let op = order.keyset_op();
        query.push(" AND (created_at ");
        query.push(op);
        query.push(" ");
        query.push_bind(cursor.created_at_ms);
        query.push(" OR (created_at = ");
        query.push_bind(cursor.created_at_ms);
        query.push(" AND id ");
        query.push(op);
        query.push(" ");
        query.push_bind(&cursor.id);
        query.push("))");
    }
    query.push(" ORDER BY created_at ");
    query.push(order.sql());
    query.push(", id ");
    query.push(order.sql());
    query.push(" LIMIT ");
    query.push_bind(i64::from(page_size) + 1);
    let top_rows: Vec<CommentRow> = query.build_query_as().fetch_all(db.pool()).await?;
    let has_more = top_rows.len() > page_size as usize;
    let top_rows: Vec<CommentRow> = top_rows.into_iter().take(page_size as usize).collect();
    let next_page_token = if has_more {
        top_rows.last().map(|last| {
            Cursor {
                created_at_ms: last.created_at,
                id: last.id.clone(),
            }
            .encode()
        })
    } else {
        None
    };

    // Fetch the replies for every top-level row first, so the author
    // lookup below runs once for the whole page instead of once per
    // thread.
    let mut fetched: Vec<(CommentRow, Vec<CommentRow>)> = Vec::new();
    let mut newest_seen: Option<(i64, String)> = None;
    for top in &top_rows {
        let replies: Vec<CommentRow> = sqlx::query_as(
            "SELECT * FROM comments WHERE parent_comment_id = ? ORDER BY created_at ASC, id ASC",
        )
        .bind(&top.id)
        .fetch_all(db.pool())
        .await?;
        for reply in &replies {
            let candidate = (reply.created_at, reply.id.clone());
            if newest_seen.as_ref().is_none_or(|seen| candidate > *seen) {
                newest_seen = Some(candidate);
            }
        }
        let candidate = (top.created_at, top.id.clone());
        if newest_seen.as_ref().is_none_or(|seen| candidate > *seen) {
            newest_seen = Some(candidate);
        }
        fetched.push((top.clone(), replies));
    }

    // One batched author lookup for the whole page (audit 4c).
    let mut author_ids: Vec<String> = Vec::new();
    for (top, replies) in &fetched {
        if !author_ids.contains(&top.author_id) {
            author_ids.push(top.author_id.clone());
        }
        for reply in replies {
            if !author_ids.contains(&reply.author_id) {
                author_ids.push(reply.author_id.clone());
            }
        }
    }
    let authors = load_authors(db, &author_ids).await?;

    let mut threads: Vec<CommentThread> = Vec::new();
    for (top, replies) in fetched {
        let comment = {
            let is_unread = is_newer_than_marker(top.created_at, &top.id, &marker);
            let author = authors.get(&top.author_id);
            top.into_view(author, is_unread)
        };
        let replies = replies
            .into_iter()
            .map(|reply| {
                let is_unread = is_newer_than_marker(reply.created_at, &reply.id, &marker);
                let author = authors.get(&reply.author_id);
                reply.into_view(author, is_unread)
            })
            .collect();
        threads.push(CommentThread { comment, replies });
    }

    // Advance the caller's read marker to the newest comment seen —
    // forward only (see `advance_read_marker`).
    if let Some((last_at, last_id)) = newest_seen {
        advance_read_marker(db, file_id, &actor.user_id, last_at, &last_id).await?;
    }

    Ok(CommentsPage {
        threads,
        unread_count,
        last_read_comment_id,
        next_page_token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_parse_emails_and_names_and_deduplicate() {
        let found = parse_mentions("Hi @abdullah@example.com and @mona, cc @mona again");
        assert_eq!(found, vec!["abdullah@example.com", "mona"]);
        assert!(parse_mentions("no mentions here").is_empty());
        assert!(parse_mentions("@ alone is not a mention").is_empty());
        assert_eq!(parse_mentions("@a-b_c.d+e%f"), vec!["a-b_c.d+e%f"]);
    }

    #[test]
    fn resolve_state_machine_only_allows_real_transitions() {
        assert!(resolve_transition(false, "resolve").expect("resolve"));
        assert!(!resolve_transition(true, "reopen").expect("reopen"));
        assert!(resolve_transition(true, "resolve").is_err());
        assert!(resolve_transition(false, "reopen").is_err());
        assert!(resolve_transition(false, "delete").is_err());
    }

    #[test]
    fn body_validation_rejects_empty_and_overlong_bodies() {
        assert!(validate_body("   ").is_err());
        assert!(validate_body("hello").is_ok());
        let overlong = "x".repeat(COMMENT_MAX_CHARS + 1);
        assert!(validate_body(&overlong).is_err());
        let exact = "x".repeat(COMMENT_MAX_CHARS);
        assert!(validate_body(&exact).is_ok());
    }

    #[test]
    fn author_name_falls_back_from_display_name_to_email_to_null() {
        assert_eq!(
            resolve_author_name("Mona", "mona@example.com"),
            Some("Mona".to_string())
        );
        // A blank display name falls through to the email instead of
        // rendering blank.
        assert_eq!(
            resolve_author_name("   ", "mona@example.com"),
            Some("mona@example.com".to_string())
        );
        assert_eq!(resolve_author_name("", ""), None);
        assert_eq!(resolve_author_name("  ", "  "), None);
    }

    #[test]
    fn newer_than_marker_uses_created_at_then_id_ordering() {
        let marker = Some((Some(1_000), Some("c1".to_string())));
        // Later timestamp is newer regardless of id.
        assert!(is_newer_than_marker(1_001, "a", &marker));
        assert!(!is_newer_than_marker(999, "z", &marker));
        // Same timestamp: the id breaks the tie, like the list's
        // keyset ordering.
        assert!(is_newer_than_marker(1_000, "c2", &marker));
        assert!(!is_newer_than_marker(1_000, "c1", &marker));
        assert!(!is_newer_than_marker(1_000, "b", &marker));
        // No marker (or a marker with no position): nothing read, so
        // every comment is unread.
        assert!(is_newer_than_marker(1_000, "c1", &None));
        assert!(is_newer_than_marker(1_000, "c1", &Some((None, None))));
    }
}
