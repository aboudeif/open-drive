//! Integration tests for Stream 3 file/folder routes: a real axum router
//! over a real SQLite file with the full migration set applied.
//!
//! Authentication is supplied by the test-only middleware
//! (`routes::auth::test_auth_middleware`), which reads `x-test-user-id`
//! and inserts a `CurrentUser`. Production routing never mounts it.
//!
//! NOTE: these tests assume the coordinator has resolved the duplicate
//! `0013_*` migration versions (several streams each wrote a `0013`
//! file; sqlx requires unique versions). Until then `Db::connect` fails
//! here — that is an assembly issue, not a Stream 3 defect.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use open_drive::routes::auth::test_auth_middleware;
use open_drive::routes::files::routes as files_routes;
use open_drive::routes::tus::routes as tus_routes;
use open_drive::state::AppState;
use open_drive_core::config::Config;
use open_drive_core::db::{Db, now_epoch_ms};
use open_drive_core::storage::LocalBlobStore;
use serde_json::{Value, json};
use tower::ServiceExt;

const OWNER_ID: &str = "user-owner";
const OTHER_ID: &str = "user-other";
/// Days of trash age faked (via SQL) to pass the retention window.
const TRASH_AGE_DAYS: i64 = 40;
/// Milliseconds in one day.
const MILLIS_PER_DAY: i64 = 86_400_000;

/// Disambiguates test directories started in the same clock tick.
static TEST_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub struct TestApp {
    pub app: Router,
    pub db: Db,
    #[allow(dead_code)]
    pub dir: PathBuf,
}

async fn test_app() -> TestApp {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let sequence = TEST_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("open-drive-stream3-files-test-{nanos}-{sequence}"));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("test.db");
    let mut vars = HashMap::new();
    vars.insert(
        "OPEN_DRIVE_DATABASE_URL".to_string(),
        format!("sqlite://{}", db_path.display()),
    );
    vars.insert(
        "OPEN_DRIVE_SECRET_KEY".to_string(),
        "test-only-secret-key".to_string(),
    );
    let config = Config::from_map(&vars).expect("test config must load");
    let db = Db::connect(&config).await.expect("migrations must apply");
    let state = AppState::new(
        Arc::new(config),
        db.clone(),
        LocalBlobStore::new(dir.join("blobs")),
    );
    let app: Router<AppState> = Router::new().nest(
        "/v1",
        Router::new()
            .merge(files_routes(state.clone()))
            .merge(tus_routes(state.clone())),
    );
    let app = app
        .layer(axum::middleware::from_fn(test_auth_middleware))
        .with_state(state);
    TestApp { app, db, dir }
}

async fn seed_user(db: &Db, id: &str) {
    let now_ms = now_epoch_ms();
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, display_name, created_at, updated_at) \
         VALUES (?, ?, 'test-only-hash', 'Test', ?, ?)",
    )
    .bind(id)
    .bind(format!("{id}@example.invalid"))
    .bind(now_ms)
    .bind(now_ms)
    .execute(db.pool())
    .await
    .expect("seed user");
}

/// One JSON call. `user` is a user id; `None` means unauthenticated.
async fn call_json(
    app: &Router,
    method: Method,
    uri: &str,
    user: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _headers, bytes) = call_raw(app, method, uri, user, None, body).await;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("response body must be JSON")
    };
    (status, value)
}

/// One raw call with optional extra headers and an optional JSON body.
async fn call_raw(
    app: &Router,
    method: Method,
    uri: &str,
    user: Option<&str>,
    extra_headers: Option<Vec<(&str, String)>>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(user_id) = user {
        builder = builder.header("x-test-user-id", user_id);
    }
    if let Some(headers) = extra_headers {
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
    }
    let request_body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&value).expect("encode body"))
        }
        None => Body::empty(),
    };
    let request = builder.body(request_body).expect("build request");
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("app must respond");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body")
        .to_vec();
    (status, headers, bytes)
}

/// One multipart upload call (single `file` field + optional parent).
async fn call_multipart(
    app: &Router,
    uri: &str,
    user: &str,
    filename: &str,
    content: &[u8],
    parent_id: Option<&str>,
) -> (StatusCode, Value) {
    let boundary = "stream3-test-boundary";
    let mut body: Vec<u8> = Vec::new();
    if let Some(parent) = parent_id {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Disposition: form-data; name=\"parent_id\"\r\n\r\n");
        body.extend_from_slice(parent.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let request = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("x-test-user-id", user)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .expect("build request");
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("app must respond");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body")
        .to_vec();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("response body must be JSON")
    };
    (status, value)
}

/// Minimal WAV bytes: a 44-byte RIFF header + 1 second of 8 kHz
/// 16-bit mono silence. `infer` recognises the RIFF/WAVE magic as
/// `audio/x-wav`, so the upload classifies as audio at once (the upload
/// path sniffs the staging file synchronously).
fn wav_bytes() -> Vec<u8> {
    const SAMPLE_RATE: u32 = 8000;
    const SAMPLES: usize = 8000;
    let data_len = (SAMPLES * 2) as u32;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.extend_from_slice(&vec![0u8; data_len as usize]);
    bytes
}

/// Minimal MP4 bytes: a 24-byte `ftyp` box with major brand `isom`,
/// then padding. `infer` 0.16's `is_mp4` needs bytes 4..8 to be `ftyp`
/// and bytes 8..12 to be a known brand (`isom` is one), so the upload
/// classifies as video at once.
fn mp4_bytes() -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[0..4].copy_from_slice(&24u32.to_be_bytes());
    bytes[4..8].copy_from_slice(b"ftyp");
    bytes[8..12].copy_from_slice(b"isom");
    bytes
}

#[tokio::test]
async fn folders_nest_and_bad_names_are_rejected() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let (status, top) = call_json(
        &app.app,
        Method::POST,
        "/v1/files",
        Some(OWNER_ID),
        Some(json!({"kind": "folder", "name": "Docs"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let top_id = top["id"].as_str().expect("folder id").to_string();
    let (status, child) = call_json(
        &app.app,
        Method::POST,
        "/v1/files",
        Some(OWNER_ID),
        Some(json!({"kind": "folder", "name": "2026", "parent_id": top_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(child["parent_id"].as_str(), Some(top_id.as_str()));
    for bad in ["", "a/b", ".."] {
        let (status, _) = call_json(
            &app.app,
            Method::POST,
            "/v1/files",
            Some(OWNER_ID),
            Some(json!({"kind": "folder", "name": bad, "parent_id": top_id})),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "name {bad:?} must fail"
        );
    }
    // Another user's folder is invisible.
    seed_user(&app.db, OTHER_ID).await;
    let (status, _) = call_json(
        &app.app,
        Method::GET,
        &format!("/v1/files/{top_id}"),
        Some(OTHER_ID),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // No credentials at all is a 401.
    let (status, _) = call_json(&app.app, Method::GET, "/v1/files", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn multipart_upload_download_and_range() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let content = b"range-test contents, seekable";
    let (status, file) =
        call_multipart(&app.app, "/v1/files", OWNER_ID, "hello.txt", content, None).await;
    assert_eq!(status, StatusCode::CREATED);
    let file_id = file["id"].as_str().expect("file id").to_string();
    assert_eq!(file["current_version"], 1);
    // Full download: byte-identical, detected MIME falls back to
    // application/octet-stream until Stream 4 classifies it.
    let (status, headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}/content"),
        Some(OWNER_ID),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, content);
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    assert_eq!(
        headers.get("accept-ranges").and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    assert!(headers.get("etag").is_some());
    // Range: first 5 bytes.
    let (status, headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}/content"),
        Some(OWNER_ID),
        Some(vec![("range", "bytes=0-4".to_string())]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, b"range");
    assert_eq!(
        headers.get("content-range").and_then(|v| v.to_str().ok()),
        Some(format!("bytes 0-4/{}", content.len()).as_str())
    );
    // Suffix range: last 4 bytes.
    let (status, _, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}/content"),
        Some(OWNER_ID),
        Some(vec![("range", "bytes=-4".to_string())]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, b"able");
    // Unsatisfiable range is a 416 with `bytes */size`.
    let (status, headers, _) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}/content"),
        Some(OWNER_ID),
        Some(vec![(
            "range",
            format!("bytes={}-{}", content.len(), content.len() + 11),
        )]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        headers.get("content-range").and_then(|v| v.to_str().ok()),
        Some(format!("bytes */{}", content.len()).as_str())
    );
    // A non-matching If-Range falls back to the full 200.
    let (status, _, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}/content"),
        Some(OWNER_ID),
        Some(vec![
            ("range", "bytes=0-4".to_string()),
            ("if-range", "\"some-other-etag\"".to_string()),
        ]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, content);
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn listings_paginate_with_cursors_without_dupes() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    for name in ["a.txt", "b.txt", "c.txt"] {
        let (status, _) = call_multipart(&app.app, "/v1/files", OWNER_ID, name, b"x", None).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, _) = call_json(
        &app.app,
        Method::POST,
        "/v1/files",
        Some(OWNER_ID),
        Some(json!({"kind": "folder", "name": "Sub"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let mut seen: Vec<String> = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..3 {
        let uri = match &token {
            Some(token) => format!("/v1/files?page_size=2&page_token={token}"),
            None => "/v1/files?page_size=2".to_string(),
        };
        let (status, page) = call_json(&app.app, Method::GET, &uri, Some(OWNER_ID), None).await;
        assert_eq!(status, StatusCode::OK);
        for item in page["items"].as_array().expect("items") {
            seen.push(item["id"].as_str().expect("id").to_string());
        }
        token = page["next_page_token"]
            .as_str()
            .map(|value| value.to_string());
        if token.is_none() {
            break;
        }
    }
    // 3 files + 1 folder, each exactly once.
    assert_eq!(seen.len(), 4);
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 4);
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn overwrite_versions_dedup_and_stale_rename_is_409() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let data = b"identical bytes";
    let (status, first) =
        call_multipart(&app.app, "/v1/files", OWNER_ID, "one.txt", data, None).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, second) =
        call_multipart(&app.app, "/v1/files", OWNER_ID, "two.txt", data, None).await;
    assert_eq!(status, StatusCode::CREATED);
    // Same bytes, two files: one blob, ref_count 2 (AC11).
    let blobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
        .fetch_one(app.db.pool())
        .await
        .expect("blob count");
    assert_eq!(blobs, 1);
    let ref_count: i64 = sqlx::query_scalar("SELECT ref_count FROM blobs")
        .fetch_one(app.db.pool())
        .await
        .expect("refcount");
    assert_eq!(ref_count, 2);
    // Overwrite one.txt: same file id, version 2.
    let file_id = first["id"].as_str().expect("file id").to_string();
    let (status, overwritten) = call_multipart(
        &app.app,
        "/v1/files",
        OWNER_ID,
        "one.txt",
        b"new contents!!",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(overwritten["id"].as_str(), Some(file_id.as_str()));
    assert_eq!(overwritten["current_version"], 2);
    let _ = second;
    // Stale base_version is a 409 and keeps both versions (AC5). The
    // metadata version is 1 (no rename yet) even though the content
    // version is 2 — the two counters are independent.
    let (status, file) = call_json(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}"),
        Some(OWNER_ID),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(file["version"], 1);
    assert_eq!(file["current_version"], 2);
    let (status, _) = call_json(
        &app.app,
        Method::PATCH,
        &format!("/v1/files/{file_id}"),
        Some(OWNER_ID),
        Some(json!({"name": "renamed.txt", "base_version": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, file) = call_json(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}"),
        Some(OWNER_ID),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(file["name"], "one.txt");
    assert_eq!(file["current_version"], 2);
    // Current base_version renames fine and bumps the metadata version.
    let (status, file) = call_json(
        &app.app,
        Method::PATCH,
        &format!("/v1/files/{file_id}"),
        Some(OWNER_ID),
        Some(json!({"name": "renamed.txt", "base_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(file["name"], "renamed.txt");
    assert_eq!(file["version"], 2);
    // Two concurrent renames with the same base_version: exactly one
    // wins, the other is a 409 (no silent last-write-wins).
    let uri = format!("/v1/files/{file_id}");
    let body = json!({"name": "race.txt", "base_version": 2});
    let first_call = call_json(
        &app.app,
        Method::PATCH,
        &uri,
        Some(OWNER_ID),
        Some(body.clone()),
    );
    let second_call = call_json(&app.app, Method::PATCH, &uri, Some(OWNER_ID), Some(body));
    let (first_result, second_result) = tokio::join!(first_call, second_call);
    let mut statuses = [first_result.0, second_result.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let (status, versions) = call_json(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}/versions"),
        Some(OWNER_ID),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(versions["items"].as_array().expect("versions").len(), 2);
    let _ = std::fs::remove_dir_all(&app.dir);
}

/// Per-user dedup (FR-V2, D-10): the same bytes uploaded by two
/// different users get separate blob rows — no cross-user sharing —
/// and both owners can still download their own file.
#[tokio::test]
async fn same_bytes_by_two_users_get_separate_blobs() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    seed_user(&app.db, OTHER_ID).await;
    let data = b"identical bytes, two owners";
    let (status, _) = call_multipart(&app.app, "/v1/files", OWNER_ID, "one.txt", data, None).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, other_file) =
        call_multipart(&app.app, "/v1/files", OTHER_ID, "two.txt", data, None).await;
    assert_eq!(status, StatusCode::CREATED);
    // Same bytes, two owners: two blob rows, one refcount each.
    let blobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
        .fetch_one(app.db.pool())
        .await
        .expect("blob count");
    assert_eq!(blobs, 2);
    let ref_counts: Vec<i64> = sqlx::query_scalar("SELECT ref_count FROM blobs ORDER BY owner_id")
        .fetch_all(app.db.pool())
        .await
        .expect("refcounts");
    assert_eq!(ref_counts, vec![1, 1]);
    // The second owner downloads byte-identical content.
    let other_id = other_file["id"].as_str().expect("file id").to_string();
    let (status, _, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{other_id}/content"),
        Some(OTHER_ID),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, data);
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn trash_restore_permanent_delete_keeps_activity() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let (status, file) =
        call_multipart(&app.app, "/v1/files", OWNER_ID, "gone.txt", b"bye", None).await;
    assert_eq!(status, StatusCode::CREATED);
    let file_id = file["id"].as_str().expect("file id").to_string();
    // Trash: 204, then the file is gone from reads.
    let (status, _, _) = call_raw(
        &app.app,
        Method::DELETE,
        &format!("/v1/files/{file_id}"),
        Some(OWNER_ID),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call_json(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}"),
        Some(OWNER_ID),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Restore brings it back with a new content version (v1 upload,
    // v2 delete marker, v3 restored content).
    let (status, file) = call_json(
        &app.app,
        Method::POST,
        &format!("/v1/files/{file_id}/restore"),
        Some(OWNER_ID),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(file["current_version"], 3);
    // Trash again, fake the retention window having passed, then
    // permanently delete.
    let (status, _, _) = call_raw(
        &app.app,
        Method::DELETE,
        &format!("/v1/files/{file_id}"),
        Some(OWNER_ID),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let old = now_epoch_ms() - TRASH_AGE_DAYS * MILLIS_PER_DAY;
    sqlx::query("UPDATE files SET deleted_at = ? WHERE id = ?")
        .bind(old)
        .bind(&file_id)
        .execute(app.db.pool())
        .await
        .expect("age the trash");
    let (status, _, _) = call_raw(
        &app.app,
        Method::DELETE,
        &format!("/v1/files/{file_id}?permanent=true"),
        Some(OWNER_ID),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // The file row is gone but its activity events survive (AC6).
    let files: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files WHERE id = ?")
        .bind(&file_id)
        .fetch_one(app.db.pool())
        .await
        .expect("file count");
    assert_eq!(files, 0);
    let events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM activity_events WHERE file_id = ? AND event_type = 'file.deleted'",
    )
    .bind(&file_id)
    .fetch_one(app.db.pool())
    .await
    .expect("event count");
    assert!(events >= 2, "trash + permanent delete events must survive");
    // The blob is now unreferenced; the GC job (versions service) would
    // remove it — refcount is already 0.
    let ref_count: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(ref_count), 0) FROM blobs")
        .fetch_one(app.db.pool())
        .await
        .expect("refcount");
    assert_eq!(ref_count, 0);
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn category_filter_excludes_folders_from_music_view() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    // An empty folder whose name looks like a music file: the exact
    // shape that leaked into the Music view (2026-12-09).
    let (status, folder) = call_json(
        &app.app,
        Method::POST,
        "/v1/files",
        Some(OWNER_ID),
        Some(json!({"kind": "folder", "name": "song.mp3"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let folder_id = folder["id"].as_str().expect("folder id").to_string();
    // A real audio file and a non-audio file at the same level.
    let wav = wav_bytes();
    let (status, _) = call_multipart(&app.app, "/v1/files", OWNER_ID, "song.wav", &wav, None).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) =
        call_multipart(&app.app, "/v1/files", OWNER_ID, "notes.txt", b"hello", None).await;
    assert_eq!(status, StatusCode::CREATED);

    // The audio-filtered listing (what the Music page fetches) holds
    // only audio files: no folder of any kind, and no non-audio file.
    let (status, page) = call_json(
        &app.app,
        Method::GET,
        "/v1/files?category=audio",
        Some(OWNER_ID),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "only the audio file may be listed");
    assert_eq!(items[0]["kind"].as_str(), Some("file"));
    assert_eq!(items[0]["name"].as_str(), Some("song.wav"));
    assert_eq!(items[0]["category"].as_str(), Some("audio"));
    assert!(
        items
            .iter()
            .all(|item| item["id"].as_str() != Some(folder_id.as_str())),
        "the music-named folder must never appear in the music listing"
    );

    // The unfiltered listing is unchanged: the folder is still there.
    let (status, page) = call_json(&app.app, Method::GET, "/v1/files", Some(OWNER_ID), None).await;
    assert_eq!(status, StatusCode::OK);
    let items = page["items"].as_array().expect("items");
    assert!(
        items
            .iter()
            .any(|item| item["id"].as_str() == Some(folder_id.as_str())
                && item["kind"].as_str() == Some("folder")),
        "the folder must still appear in the unfiltered listing"
    );
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn video_listing_includes_video_and_music_listing_excludes_it() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let mp4 = mp4_bytes();
    let (status, _) = call_multipart(&app.app, "/v1/files", OWNER_ID, "clip.mp4", &mp4, None).await;
    assert_eq!(status, StatusCode::CREATED);
    let wav = wav_bytes();
    let (status, _) = call_multipart(&app.app, "/v1/files", OWNER_ID, "song.wav", &wav, None).await;
    assert_eq!(status, StatusCode::CREATED);

    // The videos listing holds the video and nothing else.
    let (status, page) = call_json(
        &app.app,
        Method::GET,
        "/v1/files?category=video",
        Some(OWNER_ID),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "only the video may be listed");
    assert_eq!(items[0]["name"].as_str(), Some("clip.mp4"));
    assert_eq!(items[0]["category"].as_str(), Some("video"));

    // The music listing holds the audio file and never the video.
    let (status, page) = call_json(
        &app.app,
        Method::GET,
        "/v1/files?category=audio",
        Some(OWNER_ID),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "only the audio file may be listed");
    assert_eq!(items[0]["name"].as_str(), Some("song.wav"));
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn folder_download_returns_zip_not_json() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    seed_user(&app.db, OTHER_ID).await;
    let (status, album) = call_json(
        &app.app,
        Method::POST,
        "/v1/files",
        Some(OWNER_ID),
        Some(json!({"kind": "folder", "name": "Album"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let album_id = album["id"].as_str().expect("folder id").to_string();
    let (status, live) = call_json(
        &app.app,
        Method::POST,
        "/v1/files",
        Some(OWNER_ID),
        Some(json!({"kind": "folder", "name": "Live", "parent_id": album_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let live_id = live["id"].as_str().expect("folder id").to_string();
    let (status, _) = call_multipart(
        &app.app,
        "/v1/files",
        OWNER_ID,
        "a.txt",
        b"hello album",
        Some(&album_id),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = call_multipart(
        &app.app,
        "/v1/files",
        OWNER_ID,
        "b.txt",
        b"live track",
        Some(&live_id),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    // A file outside the folder must not end up in the archive.
    let (status, _) =
        call_multipart(&app.app, "/v1/files", OWNER_ID, "c.txt", b"outside", None).await;
    assert_eq!(status, StatusCode::CREATED);

    // The folder download is a ZIP, never JSON.
    let (status, headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{album_id}/content"),
        Some(OWNER_ID),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    let disposition = headers
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .expect("content-disposition")
        .to_string();
    assert!(
        disposition.contains("Album.zip"),
        "archive must be named after the folder: {disposition}"
    );
    assert!(
        !bytes.starts_with(b"{"),
        "a folder download must never return a JSON body"
    );
    assert!(
        bytes.starts_with(b"PK\x03\x04"),
        "the body must start with the ZIP local-file signature"
    );
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("response must be a valid ZIP");
    assert_eq!(archive.len(), 2, "exactly the folder's two live files");
    let mut names: Vec<String> = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index).expect("zip entry");
        names.push(entry.name().expect("entry name").to_string());
    }
    names.sort();
    assert_eq!(names, vec!["Live/b.txt".to_string(), "a.txt".to_string()]);
    let mut content = String::new();
    archive
        .by_name("a.txt")
        .expect("a.txt entry")
        .read_to_string(&mut content)
        .expect("read entry");
    assert_eq!(content, "hello album");
    let mut content = String::new();
    archive
        .by_name("Live/b.txt")
        .expect("Live/b.txt entry")
        .read_to_string(&mut content)
        .expect("read entry");
    assert_eq!(content, "live track");

    // `?variant=compressed` is ignored for folders: still a ZIP.
    let (status, headers, _) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{album_id}/content?variant=compressed"),
        Some(OWNER_ID),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );

    // An empty folder downloads as a valid, empty ZIP.
    let (status, empty) = call_json(
        &app.app,
        Method::POST,
        "/v1/files",
        Some(OWNER_ID),
        Some(json!({"kind": "folder", "name": "Empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let empty_id = empty["id"].as_str().expect("folder id").to_string();
    let (status, headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{empty_id}/content"),
        Some(OWNER_ID),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    let archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("response must be a valid ZIP");
    assert_eq!(archive.len(), 0, "an empty folder zips to an empty archive");

    // Access: another user gets 404, anonymous gets 401 — the folder
    // download leaks no more than the file download does.
    let (status, _, _) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{album_id}/content"),
        Some(OTHER_ID),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = call_raw(
        &app.app,
        Method::GET,
        &format!("/v1/files/{album_id}/content"),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let _ = std::fs::remove_dir_all(&app.dir);
}
