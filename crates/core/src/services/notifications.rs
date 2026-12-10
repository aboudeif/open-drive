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

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sqlx::{Sqlite, Transaction};

use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::types::{Cursor, Id, Page, PageParams, SortOrder};

/// Notification kinds (FR-M6, FL-22 "final look"). The stored strings
/// are the contract and are data, not code: see [`NOTIFICATION_KINDS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    /// Someone replied to your comment.
    Reply,
    /// Someone @mentioned you in a comment.
    Mention,
    /// Someone wrote a top-level comment on a file you own/collaborate on.
    TopLevel,
    /// Someone shared a file or folder with you (FL-22: emitted when
    /// a grant is created; never on revoke).
    ShareGranted,
}

impl NotificationKind {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Reply => "comment.reply",
            Self::Mention => "comment.mention",
            Self::TopLevel => "comment.top_level",
            Self::ShareGranted => "share.granted",
        }
    }

    /// Parse a stored string.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "comment.reply" => Ok(Self::Reply),
            "comment.mention" => Ok(Self::Mention),
            "comment.top_level" => Ok(Self::TopLevel),
            "share.granted" => Ok(Self::ShareGranted),
            _ => Err(AppError::validation_failed("notification.unknown_kind")),
        }
    }
}

/// The authoritative list of notification kinds (NFR-C5: data, not an
/// inline table in a handler). The migration's CHECK constraint mirrors
/// this list.
pub const NOTIFICATION_KINDS: [&str; 4] = [
    "comment.reply",
    "comment.mention",
    "comment.top_level",
    "share.granted",
];

/// One per-kind notification preference (FL-34 "final look"): whether
/// the user wants notifications of this kind. Absent rows mean
/// enabled (the default); only explicit opt-outs are stored.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationPreference {
    pub kind: String,
    pub enabled: bool,
}

/// Client-supplied preference update body
/// (`PATCH /api/v1/notifications/preferences`).
#[derive(Debug, Clone, Deserialize)]
pub struct SetPreferencesRequest {
    pub preferences: Vec<NotificationPreference>,
}

/// One notification as returned to its owner.
#[derive(Debug, Clone, Serialize)]
pub struct NotificationView {
    pub id: String,
    pub kind: String,
    pub file_id: String,
    /// The shared folder's id, for `share.granted` notifications on
    /// folders (FL-22). Absent for file notifications and comment
    /// notifications; `file_id` is empty for folder grants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    pub file_name: Option<String>,
    pub comment_id: Option<String>,
    pub is_read: bool,
    pub created_at: i64,
}

#[derive(Debug, sqlx::FromRow)]
struct NotificationRow {
    id: String,
    kind: String,
    file_id: Option<String>,
    folder_id: Option<String>,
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
            file_id: self.file_id.unwrap_or_default(),
            folder_id: self.folder_id,
            file_name: self.file_name,
            comment_id: self.comment_id,
            is_read: self.is_read != 0,
            created_at: self.created_at,
        }
    }
}

/// Whether `user_id` wants notifications of `kind`: `false` only when
/// an explicit opt-out row exists (FL-34). No row means enabled (the
/// default). Read inside the caller's transaction so the check and
/// the insert commit or roll back together.
async fn kind_enabled_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: &str,
    kind: &str,
) -> AppResult<bool> {
    let enabled: Option<i64> = sqlx::query_scalar(
        "SELECT enabled FROM notification_preferences WHERE user_id = ? AND kind = ?",
    )
    .bind(user_id)
    .bind(kind)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(enabled.map(|value| value != 0).unwrap_or(true))
}

/// Insert a notification inside the caller's transaction. No-ops when
/// `recipient_id == actor_id` (you never notify yourself) — the caller
/// must already have verified the recipient has access to the file.
/// Also no-ops when the recipient disabled this kind (FL-34).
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
    if !kind_enabled_in_tx(tx, recipient_id, kind.as_str()).await? {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO notifications (id, user_id, kind, file_id, folder_id, comment_id, is_read, created_at) \
         VALUES (?, ?, ?, ?, NULL, ?, 0, ?)",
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

/// Insert a `share.granted` notification inside the caller's
/// transaction (FL-22): the grantee learns a file or folder was
/// shared with them. Exactly one of `file_id` / `folder_id` is set.
/// No-ops when the recipient is the granter, and when the recipient
/// disabled the `share.granted` kind (FL-34). There is deliberately
/// no revoke counterpart: revocation is silent.
pub async fn notify_share_granted(
    tx: &mut Transaction<'_, Sqlite>,
    recipient_id: &str,
    actor_id: &str,
    file_id: Option<&str>,
    folder_id: Option<&str>,
) -> AppResult<()> {
    if recipient_id == actor_id {
        return Ok(());
    }
    if !kind_enabled_in_tx(tx, recipient_id, NotificationKind::ShareGranted.as_str()).await? {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO notifications (id, user_id, kind, file_id, folder_id, comment_id, is_read, created_at) \
         VALUES (?, ?, 'share.granted', ?, ?, NULL, 0, ?)",
    )
    .bind(Id::new().to_string())
    .bind(recipient_id)
    .bind(file_id)
    .bind(folder_id)
    .bind(now_epoch_ms())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Per-kind notification preferences for a user (FL-34): every kind
/// in [`NOTIFICATION_KINDS`] with its effective setting — an explicit
/// row when one exists, enabled by default otherwise.
pub async fn get_notification_preferences(
    db: &Db,
    user_id: &str,
) -> AppResult<Vec<NotificationPreference>> {
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT kind, enabled FROM notification_preferences WHERE user_id = ?")
            .bind(user_id)
            .fetch_all(db.pool())
            .await?;
    let stored: HashMap<String, bool> = rows
        .into_iter()
        .map(|(kind, enabled)| (kind, enabled != 0))
        .collect();
    Ok(NOTIFICATION_KINDS
        .iter()
        .map(|kind| NotificationPreference {
            kind: kind.to_string(),
            enabled: stored.get(*kind).copied().unwrap_or(true),
        })
        .collect())
}

/// Store per-kind notification preferences (FL-34): each entry must
/// name a known kind (an unknown kind is a validation error, never
/// stored), and each is upserted in one transaction. Kinds absent
/// from the request keep their current setting.
pub async fn set_notification_preferences(
    db: &Db,
    user_id: &str,
    req: &SetPreferencesRequest,
) -> AppResult<Vec<NotificationPreference>> {
    for preference in &req.preferences {
        NotificationKind::from_db_value(&preference.kind)?;
    }
    let now_ms = now_epoch_ms();
    let mut tx = db.pool().begin().await?;
    for preference in &req.preferences {
        sqlx::query(
            "INSERT INTO notification_preferences (user_id, kind, enabled, updated_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(user_id, kind) DO UPDATE SET enabled = excluded.enabled, updated_at = excluded.updated_at",
        )
        .bind(user_id)
        .bind(&preference.kind)
        .bind(i64::from(preference.enabled))
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    get_notification_preferences(db, user_id).await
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
        "SELECT n.id, n.kind, n.file_id, n.folder_id, COALESCE(f.name, fo.name) AS file_name, n.comment_id, n.is_read, n.created_at \
         FROM notifications n LEFT JOIN files f ON f.id = n.file_id \
         LEFT JOIN folders fo ON fo.id = n.folder_id WHERE n.user_id = ",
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
    use sqlx::SqlitePool;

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

    #[test]
    fn kinds_round_trip_and_match_the_data_list() {
        for kind_str in NOTIFICATION_KINDS {
            let kind = NotificationKind::from_db_value(kind_str).expect("kind");
            assert_eq!(kind.as_str(), kind_str);
        }
        assert!(NotificationKind::from_db_value("email.sent").is_err());
    }

    #[tokio::test]
    async fn notification_preferences_default_enabled_and_opt_out_persists() {
        let db = test_db().await;
        seed_user(&db, "user-1").await;
        let prefs = get_notification_preferences(&db, "user-1")
            .await
            .expect("preferences");
        assert_eq!(prefs.len(), NOTIFICATION_KINDS.len());
        assert!(prefs.iter().all(|preference| preference.enabled));
        let updated = set_notification_preferences(
            &db,
            "user-1",
            &SetPreferencesRequest {
                preferences: vec![NotificationPreference {
                    kind: "share.granted".to_string(),
                    enabled: false,
                }],
            },
        )
        .await
        .expect("set preferences");
        let granted = updated
            .iter()
            .find(|preference| preference.kind == "share.granted")
            .expect("share.granted preference");
        assert!(!granted.enabled);
        // The other kinds keep their default (enabled).
        assert!(
            updated
                .iter()
                .filter(|preference| preference.kind != "share.granted")
                .all(|preference| preference.enabled)
        );
        // An unknown kind is rejected, never stored.
        let bad = set_notification_preferences(
            &db,
            "user-1",
            &SetPreferencesRequest {
                preferences: vec![NotificationPreference {
                    kind: "email.sent".to_string(),
                    enabled: false,
                }],
            },
        )
        .await;
        assert!(bad.is_err());
    }
}
