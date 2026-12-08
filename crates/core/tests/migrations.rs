//! Integration test: the full migration set applies cleanly to a fresh
//! SQLite file, all tables exist, the FTS5 table and the append-only
//! trigger work, and a second run is a no-op (migrations are idempotent).

use std::collections::HashMap;

use open_drive_core::config::Config;
use open_drive_core::db::Db;

fn test_config(database_url: String) -> Config {
    let mut vars = HashMap::new();
    vars.insert("OPEN_DRIVE_DATABASE_URL".to_string(), database_url);
    vars.insert(
        "OPEN_DRIVE_SECRET_KEY".to_string(),
        "test-only-secret-key".to_string(),
    );
    Config::from_map(&vars).expect("test config must load")
}

fn expected_tables() -> [&'static str; 19] {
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
