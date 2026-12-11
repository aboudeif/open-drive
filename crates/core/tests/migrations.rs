//! Integration test: the full migration set applies cleanly to a fresh
//! SQLite file, all tables exist, the FTS5 table and the append-only
//! trigger work, and a second run is a no-op (migrations are idempotent).

use std::collections::HashMap;
use std::str::FromStr;

use open_drive_core::config::Config;
use open_drive_core::db::Db;
use open_drive_core::hash::BLAKE3_HEX_LEN;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

fn test_config(database_url: String) -> Config {
    let mut vars = HashMap::new();
    vars.insert("OPEN_DRIVE_DATABASE_URL".to_string(), database_url);
    vars.insert(
        "OPEN_DRIVE_SECRET_KEY".to_string(),
        "test-only-secret-key".to_string(),
    );
    Config::from_map(&vars).expect("test config must load")
}

fn expected_tables() -> [&'static str; 23] {
    [
        "users",
        "folders",
        "blobs",
        "files",
        "versions",
        "comments",
        "comment_mentions",
        "comment_read_state",
        "activity_events",
        "files_fts",
        "shares",
        "api_keys",
        "uploads",
        "jobs",
        "sessions",
        "notifications",
        "share_sessions",
        "compression_reports",
        "media_classification_lists",
        "file_classifications",
        "playlists",
        "playlist_items",
        "_sqlx_migrations",
    ]
}

#[tokio::test]
async fn migrations_apply_cleanly_and_are_idempotent() {
    let dir = std::env::temp_dir().join(format!(
        "open-drive-migration-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("test.db");
    let database_url = format!("sqlite://{}", db_path.display());

    // First run: fresh file.
    let db = Db::connect(&test_config(database_url.clone()))
        .await
        .expect("migrations must apply");
    for table in expected_tables() {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table', 'view') AND name = ?",
        )
        .bind(table)
        .fetch_one(db.pool())
        .await
        .expect("table check must run");
        assert_eq!(count, 1, "table {table} must exist after migrations");
    }

    // The append-only trigger blocks UPDATE on activity_events.
    sqlx::query("INSERT INTO activity_events (id, event_type, actor_kind, occurred_at, details, outcome) VALUES ('evt-1', 'file.uploaded', 'user', 0, '{}', 'success')")
        .execute(db.pool())
        .await
        .expect("insert must work");
    let update =
        sqlx::query("UPDATE activity_events SET event_type = 'file.deleted' WHERE id = 'evt-1'")
            .execute(db.pool())
            .await;
    assert!(update.is_err(), "UPDATE on activity_events must be blocked");
    let delete = sqlx::query("DELETE FROM activity_events WHERE id = 'evt-1'")
        .execute(db.pool())
        .await;
    assert!(delete.is_err(), "DELETE on activity_events must be blocked");

    // FTS5 table accepts inserts keyed by the files rowid.
    sqlx::query(
        "INSERT INTO files_fts(rowid, name, content) VALUES (1, 'photo.jpg', 'beach holiday')",
    )
    .execute(db.pool())
    .await
    .expect("fts insert must work");
    let found: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM files_fts WHERE files_fts MATCH 'beach'")
            .fetch_one(db.pool())
            .await
            .expect("fts query must run");
    assert_eq!(found, 1);

    drop(db);

    // Second run: same file, migrations must be a no-op, not an error.
    let _db = Db::connect(&test_config(database_url))
        .await
        .expect("migrations must be idempotent");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Migration 0023 backfill (FR-V2, decision D-10): a database at
/// version 0022 with globally-deduped blobs is split per owner, with
/// refcounts recomputed from the real references, and a pre-migration
/// backup is written before the migration runs.
#[tokio::test]
async fn migration_0023_splits_global_blobs_per_owner() {
    let dir = std::env::temp_dir().join(format!(
        "open-drive-migration-0023-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("test.db");
    let database_url = format!("sqlite://{}", db_path.display());

    // Apply migrations 1..=22 only, from the embedded set filtered
    // down — this is the pre-migration state a real deployment has.
    // (Plain `SqlitePool::connect` cannot create the file: sqlx 0.9
    // defaults `create_if_missing` to false.)
    let options = SqliteConnectOptions::from_str(&database_url)
        .expect("parse url")
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .connect_with(options)
        .await
        .expect("pool must open");
    let full = sqlx::migrate!("../../migrations");
    let old: Vec<sqlx::migrate::Migration> = full
        .migrations
        .iter()
        .filter(|migration| migration.version <= 22)
        .cloned()
        .collect();
    assert_eq!(
        old.len(),
        22,
        "the filtered set must hold migrations 1..=22"
    );
    sqlx::migrate::Migrator::with_migrations(old)
        .run(&pool)
        .await
        .expect("v0022 migrations must apply");

    // Pre-migration data in the OLD schema (blobs keyed by hash
    // alone): one content hash shared by both users (global dedup,
    // refcount 3), a derived compression blob owned by user A, and an
    // unreferenced orphan row awaiting GC.
    let shared = "a".repeat(BLAKE3_HEX_LEN);
    let derived = "b".repeat(BLAKE3_HEX_LEN);
    let orphan = "c".repeat(BLAKE3_HEX_LEN);
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, display_name, created_at, updated_at) \
         VALUES ('u-a', 'a@example.invalid', 'x', 'A', 1, 1), \
                ('u-b', 'b@example.invalid', 'x', 'B', 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("seed users");
    sqlx::query(
        "INSERT INTO folders (id, parent_id, owner_id, name, created_at, updated_at) \
         VALUES ('f-a', NULL, 'u-a', 'Root', 1, 1), \
                ('f-b', NULL, 'u-b', 'Root', 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("seed folders");
    sqlx::query("INSERT INTO blobs (hash, size_bytes, ref_count, sha256, created_at) VALUES (?, 10, 3, NULL, 1)")
        .bind(&shared)
        .execute(&pool)
        .await
        .expect("seed shared blob");
    sqlx::query("INSERT INTO blobs (hash, size_bytes, ref_count, sha256, created_at) VALUES (?, 5, 1, NULL, 1)")
        .bind(&derived)
        .execute(&pool)
        .await
        .expect("seed derived blob");
    sqlx::query("INSERT INTO blobs (hash, size_bytes, ref_count, sha256, created_at) VALUES (?, 7, 0, NULL, 1)")
        .bind(&orphan)
        .execute(&pool)
        .await
        .expect("seed orphan blob");
    sqlx::query(
        "INSERT INTO files (id, folder_id, owner_id, name, created_at, updated_at) \
         VALUES ('file-a1', 'f-a', 'u-a', 'a1.txt', 1, 1), \
                ('file-a2', 'f-a', 'u-a', 'a2.txt', 1, 1), \
                ('file-b1', 'f-b', 'u-b', 'b1.txt', 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("seed files");
    sqlx::query(
        "INSERT INTO versions (id, file_id, version, blob_hash, size_bytes, created_by, created_at, is_delete_marker) \
         VALUES ('v-a1', 'file-a1', 1, ?, 10, 'u-a', 1, 0), \
                ('v-a2', 'file-a2', 1, ?, 10, 'u-a', 1, 0), \
                ('v-b1', 'file-b1', 1, ?, 10, 'u-b', 1, 0)",
    )
    .bind(&shared)
    .bind(&shared)
    .bind(&shared)
    .execute(&pool)
    .await
    .expect("seed versions");
    sqlx::query(
        "INSERT INTO compression_reports (file_id, version_id, preset, original_size_bytes, \
         compressed_size_bytes, compressed_blob_hash, mode, summary_key, created_at, updated_at) \
         VALUES ('file-a1', 'v-a1', 'balanced', 10, 5, ?, 'lossless', 'k', 1, 1)",
    )
    .bind(&derived)
    .execute(&pool)
    .await
    .expect("seed compression report");
    drop(pool);

    // Connecting runs the full migrator (0023) — plus the backup.
    let db = Db::connect(&test_config(database_url.clone()))
        .await
        .expect("0023 must apply");
    let applied: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = 23")
            .fetch_one(db.pool())
            .await
            .expect("migration row");
    assert_eq!(applied, 1, "migration 0023 must be recorded");

    // The shared hash is split: user A keeps refcount 2 (two
    // versions), user B gets their own row with refcount 1; the
    // derived blob stays with user A at refcount 1; the orphan is
    // gone (nothing referenced it).
    let rows: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT owner_id, hash, ref_count FROM blobs ORDER BY owner_id, hash")
            .fetch_all(db.pool())
            .await
            .expect("blob rows");
    assert_eq!(
        rows,
        vec![
            ("u-a".to_string(), shared.clone(), 2),
            ("u-a".to_string(), derived.clone(), 1),
            ("u-b".to_string(), shared.clone(), 1),
        ]
    );
    // Versions and the report carry their owner's id, and the report
    // still points at the derived blob.
    let version_owners: Vec<(String, String)> =
        sqlx::query_as("SELECT id, owner_id FROM versions ORDER BY id")
            .fetch_all(db.pool())
            .await
            .expect("version owners");
    assert_eq!(
        version_owners,
        vec![
            ("v-a1".to_string(), "u-a".to_string()),
            ("v-a2".to_string(), "u-a".to_string()),
            ("v-b1".to_string(), "u-b".to_string()),
        ]
    );
    let report: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT owner_id, compressed_blob_hash FROM compression_reports WHERE file_id = 'file-a1'",
    )
    .fetch_one(db.pool())
    .await
    .expect("report row");
    assert_eq!(report, (Some("u-a".to_string()), Some(derived.clone())));
    // No foreign-key violation anywhere after the rebuild.
    let violations = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(db.pool())
        .await
        .expect("fk check must run");
    assert!(violations.is_empty(), "no FK violations after 0023");

    // Exactly one pre-migration backup, holding the OLD schema and
    // data (global rows, orphan included) — the way back if 0023 had
    // failed.
    let backup_dir = dir.join("backups");
    let backups: Vec<_> = std::fs::read_dir(&backup_dir)
        .expect("backup dir must exist")
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("pre-migration-"))
        })
        .collect();
    assert_eq!(backups.len(), 1, "exactly one pre-migration backup");
    let backup_url = format!("sqlite://{}", backups[0].path().display());
    let backup_pool = SqlitePool::connect(&backup_url)
        .await
        .expect("backup pool must open");
    let backup_schema: String =
        sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'blobs'")
            .fetch_one(&backup_pool)
            .await
            .expect("backup blobs schema");
    assert!(
        !backup_schema.contains("owner_id"),
        "backup must hold the pre-migration blobs schema"
    );
    let backup_blobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
        .fetch_one(&backup_pool)
        .await
        .expect("backup blob count");
    assert_eq!(backup_blobs, 3, "backup must hold all pre-migration rows");
    drop(backup_pool);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
