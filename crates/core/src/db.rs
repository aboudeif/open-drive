//! SQLite pool setup (doc 03 §2.3): WAL mode, `busy_timeout`,
//! `foreign_keys = ON`, embedded migrations. SQLite only — the planned
//! PostgreSQL migration (doc 03 §2.3) is a real migration, not a config
//! flip, so no second backend is wired here.

use std::str::FromStr;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

use crate::config::Config;
use crate::error::AppResult;

/// SQLite error code for a unique-constraint violation
/// (`SQLITE_CONSTRAINT_UNIQUE`, extended code 2067). The message text
/// is never inspected for anything else.
pub const SQLITE_UNIQUE_CONSTRAINT_CODE: &str = "2067";

/// SQLite error code for a locked database (`SQLITE_BUSY`, primary code
/// 5): another connection holds the write lock. The busy handler waits
/// for it, so surfacing this code means the handler gave up.
pub const SQLITE_BUSY_CODE: &str = "5";

/// SQLite extended error code when the busy handler times out
/// (`SQLITE_BUSY_TIMEOUT`, 261).
pub const SQLITE_BUSY_TIMEOUT_CODE: &str = "261";

/// SQLite extended error code for a stale read snapshot
/// (`SQLITE_BUSY_SNAPSHOT`, 517): a concurrent writer committed between
/// this statement's read and its write upgrade. It is returned
/// immediately — the busy handler does not wait for it.
pub const SQLITE_BUSY_SNAPSHOT_CODE: &str = "517";

/// Cloneable database handle. The pool is cheap to clone and is shared
/// across the whole server (handlers, job worker, services).
#[derive(Debug, Clone)]
pub struct Db {
    pool: SqlitePool,
}

impl Db {
    /// Open the pool and run embedded migrations to the latest version.
    /// The parent directory of the database file is created first so a
    /// fresh `data/` directory just works (FR-O1: download to first upload
    /// in minutes).
    pub async fn connect(config: &Config) -> AppResult<Self> {
        Self::ensure_parent_dir(&config.database_url);
        let options = SqliteConnectOptions::from_str(&config.database_url)
            .map_err(|err| {
                tracing::error!(error = %err, "invalid database url");
                crate::error::AppError::Internal
            })?
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(config.db_busy_timeout())
            .foreign_keys(true)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(config.db_max_connections)
            .connect_with(options)
            .await?;
        // Migrations live in <workspace>/migrations and are compiled into
        // the binary; the path is relative to this crate's manifest dir.
        sqlx::migrate!("../../migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    /// Build a handle from an already-open pool (used by tests).
    pub fn from_pool(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The underlying pool, for services that need it directly.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Create the parent directory of a `sqlite://...` file URL, if any.
    /// Other URL forms (e.g. in-memory) have no parent directory and are
    /// left alone. The literal prefix below is the SQLite URL scheme,
    /// not an environment-dependent value.
    fn ensure_parent_dir(database_url: &str) {
        if let Some(path) = database_url.strip_prefix("sqlite://")
            && path != ":memory:"
            && let Some(parent) = std::path::Path::new(path).parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
    }
}

/// Current UTC time as Unix epoch milliseconds, the only timestamp
/// representation in the database (doc 02 §4 adaptation: TIMESTAMPTZ →
/// INTEGER epoch ms, UTC). Server-set, never client time (FR-L3).
pub fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_ms_is_positive_and_monotonic() {
        let first = now_epoch_ms();
        let second = now_epoch_ms();
        assert!(first > 0);
        assert!(second >= first);
    }
}
