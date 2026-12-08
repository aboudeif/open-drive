//! The single audit writer (doc 02 FR-L2, FR-L3, FR-L4, FR-L8).
//!
//! **This module is the only writer of `activity_events`.** Every other
//! part of the codebase records activity by calling [`record`] inside the
//! same transaction as the change it records (so a failed write rolls
//! both back, NFR-R1). Ad-hoc inserts into `activity_events` anywhere
//! else are forbidden — grep for `activity_events` outside this file and
//! the migrations should find nothing.
//!
//! Rules enforced here:
//! - `action` must be in the event catalogue (`data/event-catalogue.json`,
//!   NFR-C5: the catalogue is data, not code).
//! - Timestamps are server-set UTC epoch milliseconds (never client time).
//! - No secrets, passwords, tokens or file contents are ever recorded —
//!   only names/IDs and old/new *metadata* values (FR-L8). Callers must
//!   not put secrets in `details`; this module cannot inspect arbitrary
//!   JSON for them, so the rule is enforced by code review + the Phase 5
//!   compliance audit.
//! - The table is append-only: a DB trigger blocks UPDATE/DELETE (FR-L4).

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use crate::db::now_epoch_ms;
use crate::error::{AppError, AppResult};
use crate::types::Id;

/// The set of valid actions, loaded once from the catalogue data file.
static CATALOGUE: OnceLock<Vec<String>> = OnceLock::new();

fn catalogue() -> AppResult<&'static Vec<String>> {
    CATALOGUE.get_or_init(|| {
        let raw = include_str!("../data/event-catalogue.json");
        let parsed: CatalogueFile =
            serde_json::from_str(raw).expect("event catalogue must be valid JSON");
        parsed
            .categories
            .into_values()
            .flatten()
            .collect::<Vec<String>>()
    });
    Ok(CATALOGUE.get().expect("catalogue initialised above"))
}

#[derive(Debug, Deserialize)]
struct CatalogueFile {
    categories: std::collections::HashMap<String, Vec<String>>,
}

/// Whether an action string is a known event (used by tests and by
/// future admin tooling that validates the catalogue).
pub fn is_known_action(action: &str) -> AppResult<bool> {
    Ok(catalogue()?.iter().any(|known| known == action))
}

/// Who performed the action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    /// A signed-in user.
    User,
    /// The server itself (background jobs, expiry sweeps).
    System,
    /// An anonymous share-link visitor.
    AnonymousLink,
}

impl ActorKind {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
            Self::AnonymousLink => "anonymous_link",
        }
    }
}

/// Whether the action succeeded, failed, or was denied.
/// Denied and failed attempts MUST be recorded too (FR-L2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Failure,
    Denied,
}

impl Outcome {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Denied => "denied",
        }
    }
}

/// One activity event to record. Fields map 1:1 to `activity_events`
/// columns (doc 03 §4.1). `id`, `occurred_at` and `seq` are server-set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityEvent {
    /// Actor user id, if any (`None` for system/anonymous events).
    pub actor_id: Option<String>,
    /// Actor kind.
    pub actor_kind: ActorKind,
    /// Human-readable actor label (e.g. display name at event time).
    pub actor_label: Option<String>,
    /// Source IP address, if known.
    pub actor_ip: Option<String>,
    /// User agent, if known.
    pub user_agent: Option<String>,
    /// Action as `resource.verb`, e.g. `file.uploaded`. Must be in the
    /// event catalogue.
    pub action: String,
    /// Target resource type, e.g. `file`, `folder`, `share`, `user`.
    pub target_type: Option<String>,
    /// Target resource id.
    pub target_id: Option<String>,
    /// File this event is about, if any. Per-file history is a filtered
    /// view of this table (`WHERE file_id = ?`, FR-L5). Deliberately NOT
    /// a foreign key: the row must survive permanent file deletion.
    pub file_id: Option<String>,
    /// Outcome of the action.
    pub outcome: Outcome,
    /// Name snapshot at event time — renames never rewrite history (FR-L3).
    pub file_name_snapshot: Option<String>,
    /// Path snapshot at event time (FR-L3).
    pub file_path_snapshot: Option<String>,
    /// Version this event concerns, if any.
    pub version_id: Option<String>,
    /// Event-specific payload: changed fields / old-new metadata only.
    /// Must never contain secrets, tokens or file contents (FR-L8).
    pub details: Value,
    /// Ties together the events of one user action (FR-L3).
    pub correlation_id: Option<String>,
}

impl ActivityEvent {
    /// Minimal constructor for a successful user action on a file.
    pub fn file_action(
        actor_id: &str,
        action: &str,
        file_id: &str,
        file_name_snapshot: &str,
    ) -> Self {
        Self {
            actor_id: Some(actor_id.to_string()),
            actor_kind: ActorKind::User,
            actor_label: None,
            actor_ip: None,
            user_agent: None,
            action: action.to_string(),
            target_type: Some("file".to_string()),
            target_id: Some(file_id.to_string()),
            file_id: Some(file_id.to_string()),
            outcome: Outcome::Success,
            file_name_snapshot: Some(file_name_snapshot.to_string()),
            file_path_snapshot: None,
            version_id: None,
            details: Value::Null,
            correlation_id: None,
        }
    }
}

/// Record one event inside the caller's transaction and return the new
/// event's id. The caller MUST pass the transaction that holds the change
/// being recorded, so both commit or both roll back (FR-L2, NFR-R1).
pub async fn record(
    tx: &mut Transaction<'_, Sqlite>,
    event: &ActivityEvent,
) -> AppResult<String> {
    if !is_known_action(&event.action)? {
        return Err(AppError::validation_failed("audit.unknown_action"));
    }
    let id = Id::new().to_string();
    let occurred_at_ms = now_epoch_ms();
    let details_json = serde_json::to_string(&event.details)?;
    sqlx::query(
        "INSERT INTO activity_events \
         (id, file_id, event_type, actor_id, actor_kind, actor_label, \
          actor_ip, user_agent, occurred_at, file_name_snapshot, \
          file_path_snapshot, version_id, details, correlation_id, \
          target_type, target_id, outcome) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&event.file_id)
    .bind(&event.action)
    .bind(&event.actor_id)
    .bind(event.actor_kind.as_str())
    .bind(&event.actor_label)
    .bind(&event.actor_ip)
    .bind(&event.user_agent)
    .bind(occurred_at_ms)
    .bind(&event.file_name_snapshot)
    .bind(&event.file_path_snapshot)
    .bind(&event.version_id)
    .bind(details_json)
    .bind(&event.correlation_id)
    .bind(&event.target_type)
    .bind(&event.target_id)
    .bind(event.outcome.as_str())
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::SqlitePool;

    /// Create an in-memory pool with just the activity table, so the
    /// audit tests do not depend on the full migration set.
    async fn test_pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::query(
            "CREATE TABLE activity_events (\
             seq INTEGER PRIMARY KEY AUTOINCREMENT, \
             id TEXT NOT NULL UNIQUE, \
             file_id TEXT, \
             event_type TEXT NOT NULL, \
             actor_id TEXT, actor_kind TEXT NOT NULL, \
             actor_label TEXT, actor_ip TEXT, user_agent TEXT, \
             occurred_at INTEGER NOT NULL, \
             file_name_snapshot TEXT, file_path_snapshot TEXT, \
             version_id TEXT, details TEXT NOT NULL DEFAULT '{}', \
             correlation_id TEXT, target_type TEXT, target_id TEXT, \
             outcome TEXT NOT NULL, \
             prev_hash TEXT, entry_hash TEXT, schema_version INTEGER NOT NULL DEFAULT 1)",
        )
        .execute(&pool)
        .await
        .expect("create test table");
        pool
    }

    #[tokio::test]
    async fn record_writes_an_event_with_server_set_timestamp() {
        let pool = test_pool().await;
        let mut tx = pool.begin().await.expect("begin tx");
        let before_ms = now_epoch_ms();
        let id = record(
            &mut tx,
            &ActivityEvent::file_action("user-1", "file.uploaded", "file-1", "photo.jpg"),
        )
        .await
        .expect("record must work");
        tx.commit().await.expect("commit");
        let row: (String, i64, String) =
            sqlx::query_as("SELECT id, occurred_at, event_type FROM activity_events")
                .fetch_one(&pool)
                .await
                .expect("fetch event");
        assert_eq!(row.0, id);
        assert!(row.1 >= before_ms);
        assert_eq!(row.2, "file.uploaded");
    }

    #[tokio::test]
    async fn unknown_action_is_rejected() {
        let pool = test_pool().await;
        let mut tx = pool.begin().await.expect("begin tx");
        let err = record(
            &mut tx,
            &ActivityEvent::file_action("user-1", "file.exploded", "file-1", "photo.jpg"),
        )
        .await
        .expect_err("unknown action must fail");
        assert_eq!(err.code(), "validation_failed");
    }

    #[test]
    fn catalogue_contains_the_core_file_and_auth_actions() {
        assert!(is_known_action("file.uploaded").expect("catalogue"));
        assert!(is_known_action("auth.login_failure").expect("catalogue"));
        assert!(is_known_action("share.link_expired").expect("catalogue"));
        assert!(!is_known_action("file.exploded").expect("catalogue"));
    }
}
