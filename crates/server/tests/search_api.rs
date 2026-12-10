//! Search + extraction integration tests (doc 04 §3.9, AC23).
//!
//! These tests run against a real SQLite file with the full migration
//! set applied (including 0013, which replaces the FTS table with a
//! stored-content table so `snippet()` works) and a real local blob
//! store. They exercise the core services, not the HTTP layer: the
//! route-level tests live in `crates/server/src/routes/search.rs`
//! (the server is a bin-only crate, so `tests/` cannot import its
//! route modules — see API-COVERAGE.md).
//!
//! NOTE: these tests call `Db::connect`, which runs every migration in
//! `migrations/`. If another stream's pending migration is broken — or
//! the duplicate `0013_*` version numbers in staging have not been
//! renumbered yet by the coordinator — these tests fail at setup, before
//! any search assertion runs. That is a staging-ordering failure, not a
//! search failure; see the Stream 6 report.

use std::collections::HashMap;
use std::sync::Arc;

use open_drive_core::BlobStore;
use open_drive_core::config::Config;
use open_drive_core::db::Db;
use open_drive_core::hash::hash_bytes;
use open_drive_core::jobs::{Job, JobKind, JobStatus};
use open_drive_core::services::Actor;
use open_drive_core::services::extraction::{ExtractCtx, ExtractPayload, handle_extract_job};
use open_drive_core::services::search::{sanitize_match_query, search_files};
use open_drive_core::storage::LocalBlobStore;

fn test_config(database_url: String) -> Config {
    let mut vars = HashMap::new();
    vars.insert("OPEN_DRIVE_DATABASE_URL".to_string(), database_url);
    vars.insert(
        "OPEN_DRIVE_SECRET_KEY".to_string(),
        "test-only-secret-key".to_string(),
    );
    Config::from_map(&vars).expect("test config must load")
}

struct Fixture {
    db: Db,
    blobs: LocalBlobStore,
    dir: std::path::PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "open-drive-search-api-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_path = dir.join("test.db");
        let db = Db::connect(&test_config(format!("sqlite://{}", db_path.display())))
            .await
            .expect("migrations must apply");
        let blobs = LocalBlobStore::new(dir.join("blobs"));
        Self { db, blobs, dir }
    }

    async fn user(&self, user_id: &str) {
        sqlx::query(
            "INSERT OR IGNORE INTO users (id, email, password_hash, display_name, created_at, updated_at) \
             VALUES (?, ?, 'x', 'Test', 0, 0)",
        )
        .bind(user_id)
        .bind(format!("{user_id}@example.com"))
        .execute(self.db.pool())
        .await
        .expect("seed user");
        sqlx::query(
            "INSERT OR IGNORE INTO folders (id, parent_id, owner_id, name, created_at, updated_at) \
             VALUES (?, NULL, ?, 'Drive', 0, 0)",
        )
        .bind(format!("folder-{user_id}"))
        .bind(user_id)
        .execute(self.db.pool())
        .await
        .expect("seed folder");
    }

    /// Seed a file whose extracted content is already stored (as if the
    /// extraction job ran): `search_content` set, `search_indexed = 1`.
    /// The FTS triggers sync the index on insert.
    async fn indexed_file(
        &self,
        file_id: &str,
        owner_id: &str,
        name: &str,
        content: &str,
        updated_at: i64,
    ) {
        self.user(owner_id).await;
        sqlx::query(
            "INSERT INTO files (id, folder_id, owner_id, name, detected_mime, category, \
             search_content, search_indexed, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'text/plain', 'other', ?, 1, ?, ?)",
        )
        .bind(file_id)
        .bind(format!("folder-{owner_id}"))
        .bind(owner_id)
        .bind(name)
        .bind(content)
        .bind(updated_at)
        .bind(updated_at)
        .execute(self.db.pool())
        .await
        .expect("seed file");
    }

    /// Seed a file with no extracted content yet (`search_indexed = 0`):
    /// name-searchable only.
    async fn unindexed_file(&self, file_id: &str, owner_id: &str, name: &str) {
        self.user(owner_id).await;
        sqlx::query(
            "INSERT INTO files (id, folder_id, owner_id, name, detected_mime, category, \
             search_content, search_indexed, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'text/plain', 'other', '', 0, 1000, 1000)",
        )
        .bind(file_id)
        .bind(format!("folder-{owner_id}"))
        .bind(owner_id)
        .bind(name)
        .execute(self.db.pool())
        .await
        .expect("seed file");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn actor(user_id: &str) -> Actor {
    Actor::new(user_id, false)
}

fn admin(user_id: &str) -> Actor {
    Actor::new(user_id, true)
}

#[tokio::test]
async fn name_and_content_search_with_name_weighted_ranking() {
    let fx = Fixture::new().await;
    // A matches in the NAME (weight 10); B matches only in the CONTENT
    // (weight 1). BM25 must rank the name match first (FR-Q1).
    fx.indexed_file(
        "file-a",
        "user-1",
        "invoice.txt",
        "nothing relevant here",
        1000,
    )
    .await;
    fx.indexed_file(
        "file-b",
        "user-1",
        "notes.txt",
        "the invoice was paid",
        2000,
    )
    .await;
    let (hits, next) = search_files(&fx.db, &actor("user-1"), "invoice", 10, None)
        .await
        .expect("search must run");
    assert!(next.is_none());
    assert_eq!(hits.len(), 2);
    assert_eq!(
        hits[0].id, "file-a",
        "name match must outrank content match"
    );
    assert_eq!(hits[1].id, "file-b");
    assert!(
        hits[0].score < hits[1].score,
        "BM25 is more negative when better"
    );
    // Excerpts come from SQLite snippet()/highlight() — which only work
    // because migration 0013 made files_fts a stored-content table.
    assert!(
        hits[0].name_highlight.contains("<mark>invoice</mark>"),
        "name highlight: {}",
        hits[0].name_highlight
    );
    assert!(
        hits[1].excerpt.contains("<mark>invoice</mark>"),
        "content excerpt: {}",
        hits[1].excerpt
    );
}

#[tokio::test]
async fn recency_breaks_a_ranking_tie() {
    let fx = Fixture::new().await;
    // Identical name and content: the newer file must come first
    // (recency tiebreak, FR-Q1).
    fx.indexed_file("file-old", "user-1", "same.txt", "same words", 1000)
        .await;
    fx.indexed_file("file-new", "user-1", "same.txt", "same words", 2000)
        .await;
    let (hits, _) = search_files(&fx.db, &actor("user-1"), "same", 10, None)
        .await
        .expect("search must run");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, "file-new");
    assert_eq!(hits[1].id, "file-old");
}

#[tokio::test]
async fn hostile_match_input_never_reaches_sqlite_raw() {
    let fx = Fixture::new().await;
    fx.indexed_file("file-a", "user-1", "report.txt", "quarterly figures", 1000)
        .await;
    // Every one of these would be a syntax error (or a different query)
    // if fed to MATCH verbatim. The sanitiser must neutralise them all
    // into a valid conjunction — or reject the input as empty, never as
    // a database error.
    for raw in [
        "report*",
        "\"unbalanced",
        "(report OR figures) NOT x",
        "NEAR(report figures)",
        "{name}: report",
        "report; DROP TABLE files; --",
        "report^",
        "-report",
        "report\\figures",
    ] {
        let result = search_files(&fx.db, &actor("user-1"), raw, 10, None).await;
        assert!(
            result.is_ok(),
            "hostile input {raw:?} must not error: {result:?}"
        );
    }
    // And the sanitiser itself is what guarantees it: the emitted
    // expression for a hostile input contains no MATCH syntax.
    let expr = sanitize_match_query("(a OR b) NOT c").expect("sanitise");
    assert_eq!(expr, "\"a\" AND \"or\" AND \"b\" AND \"not\" AND \"c\"");
    assert!(sanitize_match_query("***").is_err());
}

#[tokio::test]
async fn search_is_scoped_to_the_callers_accessible_files() {
    let fx = Fixture::new().await;
    fx.indexed_file("file-a", "user-1", "shared-word.txt", "shared-word", 1000)
        .await;
    fx.indexed_file("file-b", "user-2", "shared-word.txt", "shared-word", 1000)
        .await;
    let (hits, _) = search_files(&fx.db, &actor("user-1"), "shared-word", 10, None)
        .await
        .expect("search must run");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "file-a");
    let (hits, _) = search_files(&fx.db, &actor("user-2"), "shared-word", 10, None)
        .await
        .expect("search must run");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "file-b");
    // An admin sees both (FR-L6 admin visibility, applied to search).
    let (hits, _) = search_files(&fx.db, &admin("user-1"), "shared-word", 10, None)
        .await
        .expect("search must run");
    assert_eq!(hits.len(), 2);
}

#[tokio::test]
async fn not_indexed_files_are_name_searchable_only() {
    let fx = Fixture::new().await;
    fx.unindexed_file("file-a", "user-1", "broken.pdf").await;
    // The name matches.
    let (hits, _) = search_files(&fx.db, &actor("user-1"), "broken", 10, None)
        .await
        .expect("search must run");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "file-a");
    assert!(!hits[0].indexed, "flag must report not-indexed (FR-Q2)");
    assert_eq!(hits[0].excerpt, "", "no content, no excerpt");
    // A content-only term does not match a not-indexed file.
    let (hits, _) = search_files(&fx.db, &actor("user-1"), "revenue", 10, None)
        .await
        .expect("search must run");
    assert_eq!(hits.len(), 0);
}

#[tokio::test]
async fn trashed_files_are_not_searchable_and_renames_resync() {
    let fx = Fixture::new().await;
    fx.indexed_file("file-a", "user-1", "alpha.txt", "neutral content", 1000)
        .await;
    sqlx::query("UPDATE files SET is_deleted = 1 WHERE id = 'file-a'")
        .execute(fx.db.pool())
        .await
        .expect("trash file");
    let (hits, _) = search_files(&fx.db, &actor("user-1"), "alpha", 10, None)
        .await
        .expect("search must run");
    assert_eq!(hits.len(), 0);
    sqlx::query("UPDATE files SET is_deleted = 0, name = 'beta.txt' WHERE id = 'file-a'")
        .execute(fx.db.pool())
        .await
        .expect("restore and rename");
    let (hits, _) = search_files(&fx.db, &actor("user-1"), "alpha", 10, None)
        .await
        .expect("search must run");
    assert_eq!(hits.len(), 0, "old name must stop matching after rename");
    let (hits, _) = search_files(&fx.db, &actor("user-1"), "beta", 10, None)
        .await
        .expect("search must run");
    assert_eq!(hits.len(), 1, "new name must match (trigger sync)");
}

#[tokio::test]
async fn cursor_pagination_walks_pages_without_repeats_or_drops() {
    let fx = Fixture::new().await;
    for index in 0..3 {
        fx.indexed_file(
            &format!("file-{index}"),
            "user-1",
            &format!("doc {index}.txt"),
            "common word",
            1000 + index,
        )
        .await;
    }
    let mut seen: Vec<String> = Vec::new();
    let mut cursor = None;
    loop {
        let (hits, next) = search_files(&fx.db, &actor("user-1"), "common", 1, cursor)
            .await
            .expect("search must run");
        assert_eq!(hits.len(), 1);
        seen.push(hits[0].id.clone());
        match next {
            Some(next_cursor) => cursor = Some(next_cursor),
            None => break,
        }
    }
    assert_eq!(seen.len(), 3);
    seen.sort();
    assert_eq!(seen, ["file-0", "file-1", "file-2"]);
    // An invalid cursor is a validation error (client resets to page 1).
    let bad = open_drive_core::services::search::SearchCursor::decode("!!!bad!!!");
    assert!(bad.is_err());
}

#[tokio::test]
async fn extract_job_entry_point_indexes_a_text_file() {
    let fx = Fixture::new().await;
    fx.user("user-1").await;
    let bytes = b"job dispatched text content";
    let hash = hash_bytes(bytes);
    fx.blobs
        .put(&hash, Box::pin(std::io::Cursor::new(bytes.to_vec())))
        .await
        .expect("put blob");
    sqlx::query("INSERT INTO blobs (owner_id, hash, size_bytes, ref_count, created_at) VALUES ('user-1', ?, ?, 1, 0)")
        .bind(&hash)
        .bind(bytes.len() as i64)
        .execute(fx.db.pool())
        .await
        .expect("seed blob row");
    // The file is seeded without a current version first: files and
    // versions reference each other (0005), so the version row must
    // exist before the file can point at it.
    sqlx::query(
        "INSERT INTO files (id, folder_id, owner_id, name, detected_mime, category, \
         created_at, updated_at) \
         VALUES ('file-job', 'folder-user-1', 'user-1', 'job.txt', 'text/plain', 'other', 1000, 1000)",
    )
    .execute(fx.db.pool())
    .await
    .expect("seed file");
    sqlx::query(
        "INSERT INTO versions (id, file_id, version, owner_id, blob_hash, size_bytes, created_by, created_at) \
         VALUES ('version-job', 'file-job', 1, 'user-1', ?, ?, 'user-1', 1000)",
    )
    .bind(&hash)
    .bind(bytes.len() as i64)
    .execute(fx.db.pool())
    .await
    .expect("seed version");
    sqlx::query("UPDATE files SET current_version_id = 'version-job' WHERE id = 'file-job'")
        .execute(fx.db.pool())
        .await
        .expect("link current version");
    let ctx = ExtractCtx {
        db: fx.db.clone(),
        blobs: Arc::new(fx.blobs.clone()),
    };
    // This is the exact shape Stream 4's dispatch arm calls: a queued
    // `extract_text` job with the Stream 3 payload.
    let job = Job {
        id: "job-1".to_string(),
        kind: JobKind::ExtractText,
        payload: serde_json::json!({
            "file_id": "file-job",
            "version_id": "version-job",
            "blob_hash": hash,
        }),
        owner_id: Some("user-owner".to_string()),
        status: JobStatus::Pending,
        attempts: 0,
        max_attempts: open_drive_core::config::JOB_MAX_ATTEMPTS,
        next_retry_at_ms: None,
        last_error: None,
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    handle_extract_job(&ctx, &job)
        .await
        .expect("job must succeed");
    let row: (String, i64) =
        sqlx::query_as("SELECT search_content, search_indexed FROM files WHERE id = 'file-job'")
            .fetch_one(fx.db.pool())
            .await
            .expect("fetch file");
    assert_eq!(row.0, "job dispatched text content");
    assert_eq!(row.1, 1);
    // And the payload type itself deserialises from the Stream 3 shape.
    let payload: ExtractPayload = serde_json::from_value(serde_json::json!({
        "file_id": "f",
        "version_id": "v",
        "blob_hash": "h",
    }))
    .expect("payload shape");
    assert_eq!(payload.file_id, "f");
}
