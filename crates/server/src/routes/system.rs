//! System status endpoints (review-fix round, item 11).
//!
//! - `GET /api/v1/system/backup-status` — the pre-migration database
//!   backups `Db::backup_before_migrations` writes next to the
//!   database file (`<db-dir>/backups/pre-migration-<ms>.db`).
//!
//! That is the only real sync/backup surface in this deployment: there
//! is no sync engine, and no Litestream status is observable by the
//! server (no Litestream code or API exists in the Rust crates — only
//! `litestream.yml` at the repo root, which the server never reads),
//! so this endpoint reports exactly those backup files and invents
//! no Litestream state. An empty deployment (in-memory database, or
//! no backup taken yet) returns zero backups, not an error.

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use open_drive_core::config::{DB_BACKUP_DIR_NAME, DB_BACKUP_FILE_PREFIX, DB_BACKUP_FILE_SUFFIX};
use open_drive_core::db::Db;
use open_drive_core::error::AppResult;

use crate::state::AppState;

use super::auth::CurrentUser;

/// Build the system router. Paths are relative; the router is merged
/// into the `/api/v1` nest by `app::build_router`.
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new().route("/system/backup-status", get(backup_status_handler))
}

/// One pre-migration backup file.
#[derive(Debug, Serialize)]
struct BackupFile {
    /// File name (`pre-migration-<ms>.db`).
    name: String,
    size_bytes: u64,
    /// Creation time as epoch milliseconds, parsed from the file name
    /// (the name carries the backup's own timestamp).
    created_at_ms: i64,
}

/// Backup status for the Sync/Advanced settings tabs: how many
/// pre-migration backups exist, when the latest was taken, and the
/// file list (newest first).
#[derive(Debug, Serialize)]
struct BackupStatus {
    backup_count: usize,
    last_backup_at_ms: Option<i64>,
    backups: Vec<BackupFile>,
}

/// `GET /api/v1/system/backup-status` — list the pre-migration
/// database backups. Authenticated; any authenticated user may read
/// it (the deployment is single-user in practice, D-05).
async fn backup_status_handler(
    State(state): State<AppState>,
    _user: CurrentUser,
) -> AppResult<Json<serde_json::Value>> {
    let mut backups: Vec<BackupFile> = Vec::new();
    if let Some(db_path) = Db::database_file_path(&state.config.database_url)
        && let Some(dir) = db_path
            .parent()
            .map(|parent| parent.join(DB_BACKUP_DIR_NAME))
    {
        let mut entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            // No backups directory yet (no migration ever ran on a
            // non-empty database): zero backups, not an error.
            Err(_) => {
                return Ok(Json(serde_json::to_value(BackupStatus {
                    backup_count: 0,
                    last_backup_at_ms: None,
                    backups,
                })?));
            }
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(created_at_ms) = backup_created_at_ms(&name) else {
                // Not one of our backups (a stray file): skip it.
                continue;
            };
            let Ok(metadata) = entry.metadata().await else {
                continue;
            };
            backups.push(BackupFile {
                name,
                size_bytes: metadata.len(),
                created_at_ms,
            });
        }
        // Newest first.
        backups.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
    }
    let last_backup_at_ms = backups.first().map(|backup| backup.created_at_ms);
    let backup_count = backups.len();
    Ok(Json(serde_json::to_value(BackupStatus {
        backup_count,
        last_backup_at_ms,
        backups,
    })?))
}

/// Parse the backup time out of a `pre-migration-<ms>.db` file name.
/// `None` when the name does not match the pattern.
fn backup_created_at_ms(name: &str) -> Option<i64> {
    let rest = name.strip_prefix(DB_BACKUP_FILE_PREFIX)?;
    let millis = rest.strip_suffix(DB_BACKUP_FILE_SUFFIX)?;
    millis.parse::<i64>().ok()
}
