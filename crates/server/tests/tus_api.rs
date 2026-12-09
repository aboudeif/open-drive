//! Integration tests for Stream 3 tus routes (tus 1.0.0): a real axum
//! router over a real SQLite file with the full migration set applied.
//!
//! Authentication is supplied by the test-only middleware
//! (`routes::auth::test_auth_middleware`). The mandatory 1 GB resumable
//! test (AC3) generates deterministic bytes on the fly in 1 MiB chunks
//! and hashes incrementally — 1 GiB is never buffered in RAM.
//!
//! NOTE: these tests assume the coordinator has resolved the duplicate
//! `0013_*` migration versions (several streams each wrote a `0013`
//! file; sqlx requires unique versions).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use base64::Engine;
use open_drive::routes::auth::test_auth_middleware;
use open_drive::routes::files::routes as files_routes;
use open_drive::routes::tus::routes as tus_routes;
use open_drive::state::AppState;
use open_drive_core::config::Config;
use open_drive_core::db::{Db, now_epoch_ms};
use open_drive_core::services::auth_service::{ApiKeyAuth, AuthService, RateLimiter};
use open_drive_core::storage::LocalBlobStore;
use serde_json::Value;
use tower::ServiceExt;

const OWNER_ID: &str = "user-owner";
/// Chunk size for the resumable tests (1 MiB).
const CHUNK_SIZE: usize = 1024 * 1024;
/// The 1 GB test file: 1024 chunks of 1 MiB.
const ONE_GB_CHUNKS: u64 = 1024;
/// Total bytes of the 1 GB test file.
const ONE_GB_BYTES: u64 = ONE_GB_CHUNKS * CHUNK_SIZE as u64;
/// Download verification slice (16 MiB).
const VERIFY_SLICE: u64 = 16 * 1024 * 1024;
/// tus checksum-extension status for a chunk checksum mismatch.
const CHECKSUM_MISMATCH_STATUS: u16 = 460;
/// Chunks sent before the simulated kill in the 1 GB test (256 MiB).
const KILL_AFTER_CHUNKS: u64 = 256;

pub struct TestApp {
    pub app: Router,
    pub db: Db,
    pub config: Arc<Config>,
    #[allow(dead_code)]
    pub dir: PathBuf,
}

async fn test_app() -> TestApp {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("open-drive-stream3-tus-test-{nanos}"));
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
    let config = Arc::new(Config::from_map(&vars).expect("test config must load"));
    let db = Db::connect(&config).await.expect("migrations must apply");
    let state = AppState::new(
        config.clone(),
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
    TestApp {
        app,
        db,
        config,
        dir,
    }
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

/// Seed one root-level folder owned by `owner_id`.
async fn seed_folder(db: &Db, id: &str, owner_id: &str, name: &str) {
    let now_ms = now_epoch_ms();
    sqlx::query(
        "INSERT INTO folders (id, parent_id, owner_id, name, created_at, updated_at) \
         VALUES (?, NULL, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(owner_id)
    .bind(name)
    .bind(now_ms)
    .bind(now_ms)
    .execute(db.pool())
    .await
    .expect("seed folder");
}

/// Mint a real upload JWT for `owner_id`, bound to `folder_id`, via
/// the auth service (no HTTP key flow needed: the test builds the
/// `ApiKeyAuth` directly). The JWT secret is the test config's
/// `test-only-secret-key`, so the route verifies it.
async fn mint_upload_token(app: &TestApp, owner_id: &str, folder_id: &str) -> String {
    let auth = AuthService::new(app.db.clone(), app.config.clone(), RateLimiter::new());
    let key = ApiKeyAuth {
        key_id: "test-key".to_string(),
        owner_id: owner_id.to_string(),
        scopes: vec!["uploads:create".to_string()],
        root_folder_id: None,
        origins: vec![],
    };
    let token = auth
        .mint_upload_token(&key, folder_id, Some(vec!["upload".to_string()]), None)
        .await
        .expect("mint upload token");
    token.token
}

/// One tus call with a raw body. Returns status, headers, body bytes.
async fn tus_call(
    app: &Router,
    method: Method,
    uri: &str,
    user: Option<&str>,
    headers: &[(&str, String)],
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(user_id) = user {
        builder = builder.header("x-test-user-id", user_id);
    }
    for (name, value) in headers {
        builder = builder.header(*name, value.clone());
    }
    let request = builder.body(Body::from(body)).expect("build request");
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("app must respond");
    let status = response.status();
    let response_headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body")
        .to_vec();
    (status, response_headers, bytes)
}

fn tus_headers() -> Vec<(&'static str, String)> {
    vec![("tus-resumable", "1.0.0".to_string())]
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

/// Deterministic chunk bytes for chunk `index`: xorshift64* seeded from
/// the chunk index, so any chunk can be regenerated without state (the
/// "kill" in the 1 GB test just stops sending; the resume regenerates
/// the same bytes from the index).
fn chunk_bytes(index: u64) -> Vec<u8> {
    let mut state =
        0x9E37_79B9_7F4A_7C15u64 ^ index.wrapping_add(1).wrapping_mul(0x2545_F491_4F6C_DD1D);
    let mut out = Vec::with_capacity(CHUNK_SIZE);
    while out.len() < CHUNK_SIZE {
        // xorshift64*.
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let word = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.truncate(CHUNK_SIZE);
    out
}

/// Expected BLAKE3 hex of the 1 GB file, computed incrementally.
fn expected_hash() -> String {
    let mut hasher = blake3::Hasher::new();
    for index in 0..ONE_GB_CHUNKS {
        hasher.update(&chunk_bytes(index));
    }
    hasher.finalize().to_hex().to_string()
}

async fn create_upload(
    app: &Router,
    length: u64,
    filename: &str,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let metadata = base64::engine::general_purpose::STANDARD.encode(filename);
    tus_call(
        app,
        Method::POST,
        "/v1/uploads",
        Some(OWNER_ID),
        &[
            ("tus-resumable", "1.0.0".to_string()),
            ("upload-length", length.to_string()),
            ("upload-metadata", format!("filename {metadata}")),
        ],
        Vec::new(),
    )
    .await
}

async fn patch_chunk(
    app: &Router,
    url: &str,
    offset: u64,
    chunk: Vec<u8>,
    checksum: Option<String>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut headers = vec![
        ("tus-resumable", "1.0.0".to_string()),
        ("upload-offset", offset.to_string()),
        (
            "content-type",
            "application/offset+octet-stream".to_string(),
        ),
    ];
    if let Some(digest) = checksum {
        headers.push(("upload-checksum", format!("sha256 {digest}")));
    }
    tus_call(app, Method::PATCH, url, Some(OWNER_ID), &headers, chunk).await
}

#[tokio::test]
async fn options_advertises_tus_and_head_reports_offset() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let (status, headers, _) = tus_call(
        &app.app,
        Method::OPTIONS,
        "/v1/uploads",
        Some(OWNER_ID),
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(header(&headers, "tus-version"), Some("1.0.0"));
    let extensions = header(&headers, "tus-extension").expect("extensions");
    for extension in [
        "creation",
        "creation-with-upload",
        "termination",
        "expiration",
        "checksum",
    ] {
        assert!(extensions.contains(extension), "missing {extension}");
    }
    assert_eq!(header(&headers, "tus-checksum-algorithm"), Some("sha256"));
    assert!(header(&headers, "tus-max-size").is_some());
    // Missing Tus-Resumable is a 412.
    let (status, _, _) = tus_call(
        &app.app,
        Method::POST,
        "/v1/uploads",
        Some(OWNER_ID),
        &[("upload-length", "4".to_string())],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    // Create, HEAD, PATCH, wrong-offset 409, DELETE.
    let (status, headers, _) = create_upload(&app.app, 10, "hello.txt").await;
    assert_eq!(status, StatusCode::CREATED);
    let location = header(&headers, "location").expect("location").to_string();
    assert!(location.contains("/v1/uploads/"));
    let upload_url = location
        .split("/v1/uploads/")
        .nth(1)
        .map(|id| format!("/v1/uploads/{id}"))
        .expect("upload id");
    let (status, headers, _) = tus_call(
        &app.app,
        Method::HEAD,
        &upload_url,
        Some(OWNER_ID),
        &tus_headers(),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "upload-offset"), Some("0"));
    assert_eq!(header(&headers, "upload-length"), Some("10"));
    assert!(header(&headers, "upload-expires").is_some());
    // Wrong offset → 409.
    let (status, _, _) = patch_chunk(&app.app, &upload_url, 5, b"hello".to_vec(), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    // Right offset → 204 with the new offset.
    let (status, headers, _) = patch_chunk(&app.app, &upload_url, 0, b"hello".to_vec(), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(header(&headers, "upload-offset"), Some("5"));
    // Terminate → HEAD is a 404 afterwards.
    let (status, _, _) = tus_call(
        &app.app,
        Method::DELETE,
        &upload_url,
        Some(OWNER_ID),
        &tus_headers(),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = tus_call(
        &app.app,
        Method::HEAD,
        &upload_url,
        Some(OWNER_ID),
        &tus_headers(),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn checksum_mismatch_is_460_and_keeps_nothing() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let (status, headers, _) = create_upload(&app.app, 5, "a.txt").await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_url = header(&headers, "location")
        .expect("location")
        .split("/v1/uploads/")
        .nth(1)
        .map(|id| format!("/v1/uploads/{id}"))
        .expect("upload id");
    // Wrong SHA-256 for this chunk.
    let bad = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
    let (status, _, _) = patch_chunk(&app.app, &upload_url, 0, b"hello".to_vec(), Some(bad)).await;
    assert_eq!(status.as_u16(), CHECKSUM_MISMATCH_STATUS);
    // Offset did not move and the bytes were truncated.
    let (status, headers, _) = tus_call(
        &app.app,
        Method::HEAD,
        &upload_url,
        Some(OWNER_ID),
        &tus_headers(),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "upload-offset"), Some("0"));
    // Correct SHA-256 completes the chunk.
    let mut hasher = sha2::Sha256::new();
    use sha2::Digest;
    hasher.update(b"hello");
    let good = base64::engine::general_purpose::STANDARD.encode(hasher.finalize());
    let (status, headers, _) =
        patch_chunk(&app.app, &upload_url, 0, b"hello".to_vec(), Some(good)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(header(&headers, "upload-offset"), Some("5"));
    assert!(header(&headers, "x-file-id").is_some());
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn expired_upload_reports_410() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let (status, headers, _) = create_upload(&app.app, 5, "a.txt").await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_id = header(&headers, "location")
        .expect("location")
        .split("/v1/uploads/")
        .nth(1)
        .expect("upload id")
        .to_string();
    sqlx::query("UPDATE uploads SET expires_at = 0 WHERE id = ?")
        .bind(&upload_id)
        .execute(app.db.pool())
        .await
        .expect("expire");
    let (status, _, _) = tus_call(
        &app.app,
        Method::HEAD,
        &format!("/v1/uploads/{upload_id}"),
        Some(OWNER_ID),
        &tus_headers(),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    let _ = std::fs::remove_dir_all(&app.dir);
}

#[tokio::test]
async fn creation_with_upload_completes_in_one_request() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let metadata = base64::engine::general_purpose::STANDARD.encode("one-shot.txt");
    let (status, headers, _) = tus_call(
        &app.app,
        Method::POST,
        "/v1/uploads",
        Some(OWNER_ID),
        &[
            ("tus-resumable", "1.0.0".to_string()),
            ("upload-length", "3".to_string()),
            ("upload-metadata", format!("filename {metadata}")),
            ("upload-offset", "0".to_string()),
            (
                "content-type",
                "application/offset+octet-stream".to_string(),
            ),
        ],
        b"abc".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let file_id = header(&headers, "x-file-id")
        .expect("x-file-id")
        .to_string();
    let (status, headers, bytes) = tus_call(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}/content"),
        Some(OWNER_ID),
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"abc");
    let _ = headers;
    let _ = std::fs::remove_dir_all(&app.dir);
}

/// AC3: upload 1 GiB over a killed-and-resumed connection; the result
/// is byte-identical (BLAKE3-verified). The "kill" is stopping PATCHes
/// after 256 MiB; the resume re-reads the offset with HEAD and carries
/// on. Bytes are generated deterministically per chunk index and hashed
/// incrementally — 1 GiB is never held in RAM, on either side: the
/// download is verified in 16 MiB Range slices.
#[tokio::test]
async fn one_gb_resumable_upload_survives_a_kill_and_resumes() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    let (status, headers, _) = create_upload(&app.app, ONE_GB_BYTES, "gigabyte.bin").await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_url = header(&headers, "location")
        .expect("location")
        .split("/v1/uploads/")
        .nth(1)
        .map(|id| format!("/v1/uploads/{id}"))
        .expect("upload id");
    // Phase 1: send the first 256 MiB, then "kill" the connection.
    let kill_after: u64 = KILL_AFTER_CHUNKS;
    let mut offset: u64 = 0;
    for index in 0..kill_after {
        let (status, headers, _) =
            patch_chunk(&app.app, &upload_url, offset, chunk_bytes(index), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        offset += CHUNK_SIZE as u64;
        assert_eq!(
            header(&headers, "upload-offset"),
            Some(offset.to_string().as_str())
        );
    }
    // The "kill": no more PATCHes for a while. HEAD reports the offset.
    let (status, headers, _) = tus_call(
        &app.app,
        Method::HEAD,
        &upload_url,
        Some(OWNER_ID),
        &tus_headers(),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let resumed_offset: u64 = header(&headers, "upload-offset")
        .expect("offset")
        .parse()
        .expect("offset number");
    assert_eq!(resumed_offset, kill_after * CHUNK_SIZE as u64);
    // Phase 2: resume from the reported offset to the end.
    let mut file_id: Option<String> = None;
    for index in kill_after..ONE_GB_CHUNKS {
        let (status, headers, _) =
            patch_chunk(&app.app, &upload_url, offset, chunk_bytes(index), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        offset += CHUNK_SIZE as u64;
        if index == ONE_GB_CHUNKS - 1 {
            file_id = header(&headers, "x-file-id").map(|value| value.to_string());
        }
    }
    assert_eq!(offset, ONE_GB_BYTES);
    let file_id = file_id.expect("completion must report the file id");
    // Verify byte-identical: download in 16 MiB Range slices, hashing
    // incrementally, and compare with the expected BLAKE3 digest.
    let mut hasher = blake3::Hasher::new();
    let mut start: u64 = 0;
    while start < ONE_GB_BYTES {
        let end = (start + VERIFY_SLICE).min(ONE_GB_BYTES) - 1;
        let (status, _, bytes) = tus_call(
            &app.app,
            Method::GET,
            &format!("/v1/files/{file_id}/content"),
            Some(OWNER_ID),
            &[("range", format!("bytes={start}-{end}"))],
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(bytes.len() as u64, end - start + 1);
        hasher.update(&bytes);
        start = end + 1;
    }
    assert_eq!(hasher.finalize().to_hex().to_string(), expected_hash());
    // The file metadata agrees, and the blob has refcount 1.
    let (status, headers, bytes) = tus_call(
        &app.app,
        Method::GET,
        &format!("/v1/files/{file_id}"),
        Some(OWNER_ID),
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let _ = headers;
    let value: Value = serde_json::from_slice(&bytes).expect("file JSON");
    assert_eq!(value["size_bytes"], ONE_GB_BYTES);
    assert_eq!(value["current_version"], 1);
    let ref_count: i64 = sqlx::query_scalar("SELECT ref_count FROM blobs")
        .fetch_one(app.db.pool())
        .await
        .expect("refcount");
    assert_eq!(ref_count, 1);
    let _ = std::fs::remove_dir_all(&app.dir);
}

/// Upload-JWT auth (coordinator fix, 2026-12-08): a minted upload
/// token alone — no session, no `x-test-user-id` — creates an upload
/// in the folder the token is bound to, and the status endpoint
/// answers it too. Before the fix this 401d on the first call,
/// because `verify_api_jwt` deliberately rejects `kind = "upload"`.
#[tokio::test]
async fn tus_create_with_upload_jwt_lands_in_minted_folder() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    seed_folder(&app.db, "folder-target", OWNER_ID, "Target").await;
    let token = mint_upload_token(&app, OWNER_ID, "folder-target").await;
    let auth = format!("Bearer {token}");
    let name = base64::engine::general_purpose::STANDARD.encode("jwt.txt");

    let (status, headers, _) = tus_call(
        &app.app,
        Method::POST,
        "/v1/uploads",
        None,
        &[
            ("tus-resumable", "1.0.0".to_string()),
            ("upload-length", "5".to_string()),
            ("upload-metadata", format!("filename {name}")),
            ("authorization", auth.clone()),
        ],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_id = header(&headers, "location")
        .expect("location")
        .split("/v1/uploads/")
        .nth(1)
        .expect("upload id")
        .to_string();

    // The session row carries the minted folder.
    let folder_id: Option<String> =
        sqlx::query_scalar("SELECT folder_id FROM uploads WHERE id = ?")
            .bind(&upload_id)
            .fetch_one(app.db.pool())
            .await
            .expect("session row");
    assert_eq!(folder_id.as_deref(), Some("folder-target"));

    // The status endpoint answers the same token.
    let (status, _, body) = tus_call(
        &app.app,
        Method::GET,
        &format!("/v1/uploads/{upload_id}"),
        None,
        &[("authorization", auth)],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_slice(&body).expect("status JSON");
    assert_eq!(value["status"], "created");
    assert_eq!(value["file_id"], Value::Null);
    let _ = std::fs::remove_dir_all(&app.dir);
}

/// The full upload-JWT flow: create + PATCH with the Bearer token
/// only, completing into the minted folder.
#[tokio::test]
async fn tus_upload_jwt_full_flow_promotes_into_minted_folder() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    seed_folder(&app.db, "folder-target", OWNER_ID, "Target").await;
    let token = mint_upload_token(&app, OWNER_ID, "folder-target").await;
    let auth = format!("Bearer {token}");
    let name = base64::engine::general_purpose::STANDARD.encode("jwt.txt");

    let (status, headers, _) = tus_call(
        &app.app,
        Method::POST,
        "/v1/uploads",
        None,
        &[
            ("tus-resumable", "1.0.0".to_string()),
            ("upload-length", "5".to_string()),
            ("upload-metadata", format!("filename {name}")),
            ("authorization", auth.clone()),
        ],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_url = header(&headers, "location")
        .expect("location")
        .split("/v1/uploads/")
        .nth(1)
        .map(|id| format!("/v1/uploads/{id}"))
        .expect("upload id");
    let upload_id = upload_url
        .split("/v1/uploads/")
        .nth(1)
        .expect("upload id")
        .to_string();

    let (status, _, _) = tus_call(
        &app.app,
        Method::PATCH,
        &upload_url,
        None,
        &[
            ("tus-resumable", "1.0.0".to_string()),
            (
                "content-type",
                "application/offset+octet-stream".to_string(),
            ),
            ("upload-offset", "0".to_string()),
            ("authorization", auth),
        ],
        b"hello".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let file_id: Option<String> = sqlx::query_scalar("SELECT file_id FROM uploads WHERE id = ?")
        .bind(&upload_id)
        .fetch_one(app.db.pool())
        .await
        .expect("session row");
    let file_id = file_id.expect("completed upload has a file id");
    let folder_id: Option<String> = sqlx::query_scalar("SELECT folder_id FROM files WHERE id = ?")
        .bind(&file_id)
        .fetch_one(app.db.pool())
        .await
        .expect("file row");
    assert_eq!(folder_id.as_deref(), Some("folder-target"));
    let _ = std::fs::remove_dir_all(&app.dir);
}

/// An upload JWT binds the upload to one folder: a `?folder_id=` that
/// disagrees with the binding is rejected (FR-E4).
#[tokio::test]
async fn tus_create_with_upload_jwt_wrong_folder_is_forbidden() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    seed_folder(&app.db, "folder-target", OWNER_ID, "Target").await;
    seed_folder(&app.db, "folder-other", OWNER_ID, "Other").await;
    let token = mint_upload_token(&app, OWNER_ID, "folder-target").await;
    let name = base64::engine::general_purpose::STANDARD.encode("jwt.txt");

    let (status, _, _) = tus_call(
        &app.app,
        Method::POST,
        "/v1/uploads?folder_id=folder-other",
        None,
        &[
            ("tus-resumable", "1.0.0".to_string()),
            ("upload-length", "5".to_string()),
            ("upload-metadata", format!("filename {name}")),
            ("authorization", format!("Bearer {token}")),
        ],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let _ = std::fs::remove_dir_all(&app.dir);
}

/// The `parent_id` Upload-Metadata key (NEED N8: the web UI's tus
/// client sends the chosen folder this way) lands the upload in that
/// folder when no `?folder_id=` is given.
#[tokio::test]
async fn tus_create_with_metadata_parent_id_lands_in_folder() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    seed_folder(&app.db, "folder-target", OWNER_ID, "Target").await;
    let name = base64::engine::general_purpose::STANDARD.encode("meta.txt");
    let parent = base64::engine::general_purpose::STANDARD.encode("folder-target");

    let (status, headers, _) = tus_call(
        &app.app,
        Method::POST,
        "/v1/uploads",
        Some(OWNER_ID),
        &[
            ("tus-resumable", "1.0.0".to_string()),
            ("upload-length", "5".to_string()),
            (
                "upload-metadata",
                format!("filename {name},parent_id {parent}"),
            ),
        ],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_id = header(&headers, "location")
        .expect("location")
        .split("/v1/uploads/")
        .nth(1)
        .expect("upload id")
        .to_string();
    let folder_id: Option<String> =
        sqlx::query_scalar("SELECT folder_id FROM uploads WHERE id = ?")
            .bind(&upload_id)
            .fetch_one(app.db.pool())
            .await
            .expect("session row");
    assert_eq!(folder_id.as_deref(), Some("folder-target"));
    let _ = std::fs::remove_dir_all(&app.dir);
}

/// Ownership still applies to upload-JWT callers: a token minted for
/// another user cannot read that user's upload session.
#[tokio::test]
async fn tus_upload_jwt_cannot_touch_other_users_session() {
    let app = test_app().await;
    seed_user(&app.db, OWNER_ID).await;
    seed_user(&app.db, "user-other").await;
    let (status, headers, _) = create_upload(&app.app, 5, "a.txt").await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_id = header(&headers, "location")
        .expect("location")
        .split("/v1/uploads/")
        .nth(1)
        .expect("upload id")
        .to_string();
    seed_folder(&app.db, "folder-other", "user-other", "Other").await;
    let token = mint_upload_token(&app, "user-other", "folder-other").await;

    let (status, _, _) = tus_call(
        &app.app,
        Method::GET,
        &format!("/v1/uploads/{upload_id}"),
        None,
        &[("authorization", format!("Bearer {token}"))],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(&app.dir);
}

/// No credential at all is still a 401 (the resolver's fallthrough).
#[tokio::test]
async fn tus_create_without_any_credential_is_unauthorized() {
    let app = test_app().await;
    let name = base64::engine::general_purpose::STANDARD.encode("anon.txt");
    let (status, _, _) = tus_call(
        &app.app,
        Method::POST,
        "/v1/uploads",
        None,
        &[
            ("tus-resumable", "1.0.0".to_string()),
            ("upload-length", "5".to_string()),
            ("upload-metadata", format!("filename {name}")),
        ],
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let _ = std::fs::remove_dir_all(&app.dir);
}
