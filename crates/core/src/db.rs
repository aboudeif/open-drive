//! SQLite pool setup (doc 03 §2.3): WAL mode, `busy_timeout`,
//! `foreign_keys = ON`, embedded migrations. SQLite only — the planned
//! PostgreSQL migration (doc 03 §2.3) is a real migration, not a config
//! flip, so no second backend is wired here.

use std::path::PathBuf;
use std::str::FromStr;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

use crate::config::{
    Config, DB_BACKUP_DIR_NAME, DB_BACKUP_FILE_PREFIX, DB_BACKUP_FILE_SUFFIX,
    DB_MIGRATION_MAX_CONNECTIONS,
};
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
    ///
    /// Migrations run on a dedicated single-connection pool with
    /// foreign-key enforcement OFF, never on the serving pool: table
    /// rebuilds (migration 0023) cannot drop a parent table while its
    /// children still reference it, so the rebuild follows the standard
    /// SQLite procedure (enforcement off during the rebuild) and the
    /// result is verified with `PRAGMA foreign_key_check` before the
    /// serving pool is built. Keeping the pragma off the serving pool
    /// also means a migration can never leave a pooled connection with
    /// enforcement disabled. Before applying any pending migration to
    /// a database that already has migrations applied, a point-in-time
    /// backup is written with `VACUUM INTO` (see
    /// `backup_before_migrations`).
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
        let migration_options = options.clone().foreign_keys(false);
        let migration_pool = SqlitePoolOptions::new()
            .max_connections(DB_MIGRATION_MAX_CONNECTIONS)
            .connect_with(migration_options)
            .await?;
        // Migrations live in <workspace>/migrations and are compiled into
        // the binary; the path is relative to this crate's manifest dir.
        let migrator = sqlx::migrate!("../../migrations");
        let applied = Self::applied_versions(&migration_pool).await?;
        let pending: Vec<i64> = migrator
            .migrations
            .iter()
            .map(|migration| migration.version)
            .filter(|version| !applied.contains(version))
            .collect();
        if !pending.is_empty() && !applied.is_empty() {
            Self::backup_before_migrations(&migration_pool, &config.database_url).await?;
        }
        migrator.run(&migration_pool).await?;
        Self::verify_foreign_keys(&migration_pool).await?;
        drop(migration_pool);
        let pool = SqlitePoolOptions::new()
            .max_connections(config.db_max_connections)
            .connect_with(options)
            .await?;
        Ok(Self { pool })
    }

    /// Versions already recorded in `_sqlx_migrations` (empty when the
    /// table does not exist yet, i.e. a fresh database).
    async fn applied_versions(pool: &SqlitePool) -> AppResult<Vec<i64>> {
        let table_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
        )
        .fetch_one(pool)
        .await?;
        if table_exists == 0 {
            return Ok(Vec::new());
        }
        let versions: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(pool)
                .await?;
        Ok(versions)
    }

    /// Write a point-in-time backup of an existing database before its
    /// pending migrations run (migration 0023; FR-O3). `VACUUM INTO`
    /// produces a consistent snapshot of a WAL-mode database, including
    /// uncheckpointed WAL content, and refuses to overwrite an existing
    /// file — the epoch-ms filename never collides. A failed backup
    /// fails startup: applying a migration without a way back is worse
    /// than not starting. In-memory databases have no file to back up
    /// and are skipped.
    async fn backup_before_migrations(pool: &SqlitePool, database_url: &str) -> AppResult<()> {
        let Some(db_path) = Self::database_file_path(database_url) else {
            return Ok(());
        };
        let backup_path = Self::backup_path_for(&db_path, now_epoch_ms());
        if let Some(parent) = backup_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                tracing::error!(error = %err, path = %backup_path.display(), "cannot create migration backup directory");
                crate::error::AppError::Internal
            })?;
        }
        // The path is a string literal in the VACUUM statement — SQLite
        // has no bind parameter for it — so a quote in it must be
        // doubled (SQLite string-literal escaping). The path comes from
        // the server's own config, never from a request, and is escaped
        // above; `AssertSqlSafe` records that audit.
        let literal = backup_path.display().to_string().replace('\'', "''");
        let statement = format!("VACUUM INTO '{literal}'");
        if let Err(err) = sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
            .execute(pool)
            .await
        {
            tracing::error!(error = %err, path = %backup_path.display(), "pre-migration backup failed");
            return Err(crate::error::AppError::Internal);
        }
        tracing::info!(path = %backup_path.display(), "pre-migration backup written");
        Ok(())
    }

    /// Fail startup when the migrated database has any foreign-key
    /// violation. Migrations run with enforcement off (see `connect`),
    /// so this is the check that the rebuilds left the schema
    /// consistent. `PRAGMA foreign_key_check` reports violations
    /// whether or not enforcement is enabled, so it is safe to run on
    /// this connection.
    async fn verify_foreign_keys(pool: &SqlitePool) -> AppResult<()> {
        let violations = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(pool)
            .await?;
        if !violations.is_empty() {
            tracing::error!(
                violations = violations.len(),
                "foreign key check failed after migrations"
            );
            return Err(crate::error::AppError::Internal);
        }
        Ok(())
    }

    /// The filesystem path of a `sqlite://...` database URL, or `None`
    /// for in-memory databases and other URL forms. Public so the
    /// backup-status route can list the pre-migration backups that
    /// live next to the database file.
    pub fn database_file_path(database_url: &str) -> Option<PathBuf> {
        let path = database_url.strip_prefix("sqlite://")?;
        let path = path.split('?').next().unwrap_or(path);
        if path == ":memory:" || path.is_empty() {
            return None;
        }
        Some(PathBuf::from(path))
    }

    /// The backup filename for `db_path` at `now_ms`:
    /// `<db-dir>/backups/pre-migration-<now_ms>.db`.
    fn backup_path_for(db_path: &std::path::Path, now_ms: i64) -> PathBuf {
        let parent = db_path.parent().unwrap_or(std::path::Path::new(""));
        parent.join(DB_BACKUP_DIR_NAME).join(format!(
            "{DB_BACKUP_FILE_PREFIX}{now_ms}{DB_BACKUP_FILE_SUFFIX}"
        ))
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

    #[test]
    fn database_file_path_accepts_file_urls_only() {
        assert_eq!(
            Db::database_file_path("sqlite://data/open-drive.db"),
            Some(PathBuf::from("data/open-drive.db"))
        );
        assert_eq!(
            Db::database_file_path("sqlite:///tmp/test.db?mode=rwc"),
            Some(PathBuf::from("/tmp/test.db"))
        );
        assert_eq!(Db::database_file_path("sqlite://:memory:"), None);
        assert_eq!(Db::database_file_path("sqlite::memory:"), None);
        assert_eq!(Db::database_file_path("sqlite://"), None);
        assert_eq!(Db::database_file_path("postgres://localhost/db"), None);
    }

    #[test]
    fn backup_path_lives_beside_the_database() {
        let path = Db::backup_path_for(
            std::path::Path::new("data/open-drive.db"),
            1_700_000_000_000,
        );
        assert_eq!(
            path,
            PathBuf::from("data/backups/pre-migration-1700000000000.db")
        );
        let bare = Db::backup_path_for(std::path::Path::new("test.db"), 42);
        assert_eq!(bare, PathBuf::from("backups/pre-migration-42.db"));
    }
}
