//! In-app notifications (doc 02 FR-M6).
//!
//! Three kinds, and only three (FR-M6): a reply to your comment, an
//! @mention of you, or a new top-level comment on a file you own or
//! collaborate on. Email/push are post-MVP.
//!
//! A notification never grants access and is never written for a user
//! without access: the comments service resolves recipients against file
//! access first (FR-M2), and this module only inserts rows it is handed.
//! Notifications are written in the same transaction as the comment that
//! caused them, so a failed comment write leaves no orphan notification
//! (NFR-R1).

use serde::Serialize;
use sqlx::{Sqlite, Transaction};

use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::types::{Cursor, Id, Page, PageParams, SortOrder};

/// Notification kinds (FR-M6). The stored strings are the contract and
/// are data, not code: see [`NOTIFICATION_KINDS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    /// Someone replied to your comment.
    Reply,
    /// Someone @mentioned you in a comment.
    Mention,
    /// Someone wrote a top-level comment on a file you own/collaborate on.
    TopLevel,
}

impl NotificationKind {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Reply => "comment.reply",
            Self::Mention => "comment.mention",
            Self::TopLevel => "comment.top_level",
        }
    }

    /// Parse a stored string.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "comment.reply" => Ok(Self::Reply),
            "comment.mention" => Ok(Self::Mention),
            "comment.top_level" => Ok(Self::TopLevel),
            _ => Err(AppError::validation_failed("notification.unknown_kind")),
        }
    }
}

/// The authoritative list of notification kinds (NFR-C5: data, not an
/// inline table in a handler). The migration's CHECK constraint mirrors
/// this list.
pub const NOTIFICATION_KINDS: [&str; 3] = ["comment.reply", "comment.mention", "comment.top_level"];

/// One notification as returned to its owner.
#[derive(Debug, Clone, Serialize)]
pub struct NotificationView {
    pub id: String,
    pub kind: String,
    pub file_id: String,
    pub file_name: Option<String>,
    pub comment_id: Option<String>,
    pub is_read: bool,
    pub created_at: i64,
}

#[derive(Debug, sqlx::FromRow)]
struct NotificationRow {
    id: String,
    kind: String,
    file_id: String,
    file_name: Option<String>,
    comment_id: Option<String>,
    is_read: i64,
    created_at: i64,
}

impl NotificationRow {
    fn into_view(self) -> NotificationView {
        NotificationView {
            id: self.id,
            kind: self.kind,
            file_id: self.file_id,
            file_name: self.file_name,
            comment_id: self.comment_id,
            is_read: self.is_read != 0,
            created_at: self.created_at,
        }
    }
}

/// Insert a notification inside the caller's transaction. No-ops when
/// `recipient_id == actor_id` (you never notify yourself) — the caller
/// must already have verified the recipient has access to the file.
pub async fn notify(
    tx: &mut Transaction<'_, Sqlite>,
    recipient_id: &str,
    actor_id: &str,
    kind: NotificationKind,
    file_id: &str,
    comment_id: &str,
) -> AppResult<()> {
    if recipient_id == actor_id {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO notifications (id, user_id, kind, file_id, comment_id, is_read, created_at) \
         VALUES (?, ?, ?, ?, ?, 0, ?)",
    )
    .bind(Id::new().to_string())
    .bind(recipient_id)
    .bind(kind.as_str())
    .bind(file_id)
    .bind(comment_id)
    .bind(now_epoch_ms())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// List the caller's notifications, newest first, cursor-paginated on
/// `(created_at, id)` via the shared [`Cursor`].
pub async fn list_notifications(
    db: &Db,
    user_id: &str,
    params: &PageParams,
    order: SortOrder,
) -> AppResult<Page<NotificationView>> {
    let page_size = params.page_size();
    let cursor = params.cursor()?;
    let mut query = sqlx::QueryBuilder::new(
        "SELECT n.id, n.kind, n.file_id, f.name AS file_name, n.comment_id, n.is_read, n.created_at \
         FROM notifications n LEFT JOIN files f ON f.id = n.file_id WHERE n.user_id = ",
    );
    query.push_bind(user_id);
    if let Some(cursor) = &cursor {
        let op = order.keyset_op();
        query.push(" AND (n.created_at ");
        query.push(op);
        query.push(" ");
        query.push_bind(cursor.created_at_ms);
        query.push(" OR (n.created_at = ");
        query.push_bind(cursor.created_at_ms);
        query.push(" AND n.id ");
        query.push(op);
        query.push(" ");
        query.push_bind(&cursor.id);
        query.push("))");
    }
    query.push(" ORDER BY n.created_at ");
    query.push(order.sql());
    query.push(", n.id ");
    query.push(order.sql());
    query.push(" LIMIT ");
    query.push_bind(i64::from(page_size) + 1);
    let rows: Vec<NotificationRow> = query.build_query_as().fetch_all(db.pool()).await?;
    let has_more = rows.len() > page_size as usize;
    let items: Vec<NotificationView> = rows
        .into_iter()
        .take(page_size as usize)
        .map(NotificationRow::into_view)
        .collect();
    let next_page_token = if has_more {
        items.last().map(|last| {
            Cursor {
                created_at_ms: last.created_at,
                id: last.id.clone(),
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

/// Number of unread notifications for a user.
pub async fn unread_count(db: &Db, user_id: &str) -> AppResult<i64> {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM notifications WHERE user_id = ? AND is_read = 0")
            .bind(user_id)
            .fetch_one(db.pool())
            .await?;
    Ok(count)
}

/// Mark one notification read. Only its owner may do so; anything else
/// is `NotFound` (never `Forbidden`, so ids cannot be probed).
pub async fn mark_notification_read(
    db: &Db,
    user_id: &str,
    notification_id: &str,
) -> AppResult<()> {
    let affected = sqlx::query(
        "UPDATE notifications SET is_read = 1 WHERE id = ? AND user_id = ? AND is_read = 0",
    )
    .bind(notification_id)
    .bind(user_id)
    .execute(db.pool())
    .await?
    .rows_affected();
    if affected == 0 {
        // Distinguish "already read" (fine, idempotent) from "not yours".
        let exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM notifications WHERE id = ? AND user_id = ?")
                .bind(notification_id)
                .bind(user_id)
                .fetch_one(db.pool())
                .await?;
        if exists == 0 {
            return Err(AppError::NotFound);
        }
    }
    Ok(())
}

/// Mark all of the caller's notifications read.
pub async fn mark_all_read(db: &Db, user_id: &str) -> AppResult<u64> {
    let affected =
        sqlx::query("UPDATE notifications SET is_read = 1 WHERE user_id = ? AND is_read = 0")
            .bind(user_id)
            .execute(db.pool())
            .await?
            .rows_affected();
    Ok(affected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip_and_match_the_data_list() {
        for kind_str in NOTIFICATION_KINDS {
            let kind = NotificationKind::from_db_value(kind_str).expect("kind");
            assert_eq!(kind.as_str(), kind_str);
        }
        assert!(NotificationKind::from_db_value("email.sent").is_err());
    }
}
