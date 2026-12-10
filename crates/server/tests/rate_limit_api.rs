//! Integration tests for the upload-create and search rate limits
//! (Phase 1, item 1.10).
//!
//! The production router ([`open_drive::app::build_router`]) layered
//! with the test-only auth middleware outermost — the same harness as
//! `api_v1.rs` — so the limits are enforced exactly as production
//! enforces them. The budgets are the named constants in `config.rs`
//! (upload creation 60/hour per user, search 120/minute per user);
//! the tests drive each budget past its limit and assert the 429
//! with the `rate_limited` code and a `Retry-After` header, plus
//! that a different user still has budget. Users come from the
//! shared [`seed_fixture`] (`user-owner` / `user-other`).

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use common::{call_raw, seed_fixture};
use open_drive::app::build_router;
use open_drive::routes::auth::test_auth_middleware;
use open_drive::state::AppState;
use open_drive_core::config::{
    Config, SEARCH_RATE_LIMIT_MAX_ATTEMPTS, UPLOAD_CREATE_RATE_LIMIT_MAX,
};
use open_drive_core::db::Db;
use open_drive_core::services::auth_service::{ApiKeyAuth, AuthService, RateLimiter};
use open_drive_core::storage::LocalBlobStore;
use serde_json::Value;
use tower::ServiceExt;

/// First budget user (seeded by [`seed_fixture`]).
const USER_A: Option<(&str, bool)> = Some(("user-owner", false));
/// Second budget user (seeded by [`seed_fixture`]).
const USER_B: Option<(&str, bool)> = Some(("user-other", false));

struct RateLimitApp {
    app: Router,
    db: Db,
    config: Arc<Config>,
    #[allow(dead_code)]
    dir: PathBuf,
}

async fn test_app() -> RateLimitApp {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("open-drive-rate-limit-test-{nanos}"));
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
    let app = build_router(state).layer(axum::middleware::from_fn(test_auth_middleware));
    RateLimitApp {
        app,
        db,
        config,
        dir,
    }
}

/// One JSON request against the app, via the shared [`call_raw`]
/// helper. Returns status, headers, parsed JSON body (or
/// `Value::Null` for an empty body).
async fn call_json(
    app: &Router,
    method: Method,
    uri: &str,
    user: Option<(&str, bool)>,
    body: Option<Value>,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let (status, headers, bytes) = call_raw(app, method, uri, user, body, extra_headers).await;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("response body must be JSON")
    };
    (status, headers, value)
}

/// One raw-bytes request (multipart bodies cannot travel as JSON).
/// Returns status, headers, parsed JSON body.
async fn call_bytes(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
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
        .expect("read body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("response body must be JSON")
    };
    (status, response_headers, value)
}

/// The `Retry-After` header as seconds, when present and numeric.
fn retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
}

/// One tus creation for `user`. Returns the status.
async fn tus_create(app: &Router, user: Option<(&str, bool)>) -> (StatusCode, HeaderMap, Value) {
    call_json(
        app,
        Method::POST,
        "/api/v1/uploads",
        user,
        None,
        &[
            ("tus-resumable", "1.0.0"),
            ("upload-length", "5"),
            ("upload-metadata", "filename aGVsbG8udHh0"),
        ],
    )
    .await
}

/// One multipart small-file upload for `user`, with a distinct file
/// name per call so no two calls version the same file. Returns the
/// status.
async fn multipart_upload(app: &Router, user: &str, index: u32) -> (StatusCode, HeaderMap, Value) {
    let boundary = "rate-limit-test-boundary";
    let filename = format!("rl-{index}.txt");
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    body.extend_from_slice(b"x");
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    call_bytes(
        app,
        Method::POST,
        "/api/v1/files",
        &[
            ("x-test-user-id", user),
            (
                "content-type",
                &format!("multipart/form-data; boundary={boundary}"),
            ),
        ],
        body,
    )
    .await
}

/// One search for `user`. Returns the status.
async fn search(app: &Router, user: Option<(&str, bool)>) -> (StatusCode, HeaderMap, Value) {
    call_json(
        app,
        Method::GET,
        "/api/v1/search?q=rl-test",
        user,
        None,
        &[],
    )
    .await
}

#[tokio::test]
async fn tus_upload_create_over_limit_is_429_with_retry_after() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // The budget is UPLOAD_CREATE_RATE_LIMIT_MAX creations per user.
    for _ in 0..UPLOAD_CREATE_RATE_LIMIT_MAX {
        let (status, _, _) = tus_create(&app.app, USER_A).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, headers, body) = tus_create(&app.app, USER_A).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["code"], "rate_limited");
    let retry_after = retry_after(&headers).expect("429 must carry Retry-After");
    assert!(
        retry_after >= 1,
        "Retry-After must be positive: {retry_after}"
    );
    // The limit is per user: another user still has budget.
    let (status, _, _) = tus_create(&app.app, USER_B).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn multipart_upload_over_limit_is_429() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    for index in 0..UPLOAD_CREATE_RATE_LIMIT_MAX {
        let (status, _, _) = multipart_upload(&app.app, "user-owner", index).await;
        assert_eq!(status, StatusCode::CREATED, "upload {index} must succeed");
    }
    let (status, headers, body) = multipart_upload(&app.app, "user-owner", 999).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["code"], "rate_limited");
    assert!(retry_after(&headers).is_some_and(|secs| secs >= 1));
}

#[tokio::test]
async fn search_over_limit_is_429_with_retry_after_and_per_user() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // The budget is SEARCH_RATE_LIMIT_MAX_ATTEMPTS searches per user.
    for _ in 0..SEARCH_RATE_LIMIT_MAX_ATTEMPTS {
        let (status, _, _) = search(&app.app, USER_A).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, headers, body) = search(&app.app, USER_A).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["code"], "rate_limited");
    let retry_after = retry_after(&headers).expect("429 must carry Retry-After");
    assert!(
        retry_after >= 1,
        "Retry-After must be positive: {retry_after}"
    );
    // The limit is per user: another user still has budget.
    let (status, _, _) = search(&app.app, USER_B).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn upload_jwt_creation_counts_toward_the_same_user_budget() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // Mint a real upload JWT for user-owner (same pattern as
    // tus_api.rs), bound to a folder owned by that user.
    let auth = AuthService::new(app.db.clone(), app.config.clone(), RateLimiter::new());
    let key = ApiKeyAuth {
        key_id: "test-key".to_string(),
        owner_id: "user-owner".to_string(),
        scopes: vec!["uploads:create".to_string()],
        root_folder_id: None,
        origins: vec![],
    };
    let folder_id = "rl-folder".to_string();
    let now = open_drive_core::db::now_epoch_ms();
    sqlx::query(
        "INSERT INTO folders (id, parent_id, owner_id, name, created_at, updated_at) \
         VALUES (?, NULL, ?, 'Drive', ?, ?)",
    )
    .bind(&folder_id)
    .bind("user-owner")
    .bind(now)
    .bind(now)
    .execute(app.db.pool())
    .await
    .expect("seed folder");
    let token = auth
        .mint_upload_token(&key, &folder_id, Some(vec!["upload".to_string()]), None)
        .await
        .expect("mint upload token")
        .token;
    let auth_header = format!("Bearer {token}");
    // Spend the whole budget as the session/test caller, then one
    // creation with the upload JWT must also be limited: the key is
    // the user id, not the credential kind.
    for _ in 0..UPLOAD_CREATE_RATE_LIMIT_MAX {
        let (status, _, _) = tus_create(&app.app, USER_A).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, _, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/uploads",
        None,
        None,
        &[
            ("authorization", auth_header.as_str()),
            ("tus-resumable", "1.0.0"),
            ("upload-length", "5"),
            ("upload-metadata", "filename aGVsbG8udHh0"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["code"], "rate_limited");
}
