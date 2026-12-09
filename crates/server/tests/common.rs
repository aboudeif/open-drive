//! Shared harness for the Stream 5 integration tests.
//!
//! Every test runs a real axum router (the Stream 5 routes merged) over
//! a real SQLite file with the full migration set applied, including
//! `0013_stream5_notifications` and `0013_stream5_share_sessions`.
//!
//! Authentication is supplied by the test-only middleware
//! (`routes::auth::test_auth_middleware`), which reads `x-test-user-id`
//! / `x-test-admin` headers and inserts a `CurrentUser`. Production
//! routing never mounts that middleware — Stream 2's auth layer inserts
//! the same extension type instead.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use open_drive::routes::activity::routes as activity_routes;
use open_drive::routes::auth::test_auth_middleware;
use open_drive::routes::comments::routes as comments_routes;
use open_drive::routes::favorites::routes as favorites_routes;
use open_drive::routes::shares::public_routes as shares_public_routes;
use open_drive::routes::shares::routes as shares_routes;
use open_drive::state::AppState;
use open_drive_core::config::Config;
use open_drive_core::db::{Db, now_epoch_ms};
use open_drive_core::storage::LocalBlobStore;
use serde_json::Value;
use tower::ServiceExt;

/// A test app plus its database and temp dir (kept alive by the test).
/// Shared by the suites; some suites (e.g. `api_v1`) build their own
/// app from the production router and only use the `call`/`seed`
/// helpers, so the unused items are allowed here.
#[allow(dead_code)]
pub struct TestApp {
    pub app: Router,
    pub db: Db,
    #[allow(dead_code)]
    pub dir: PathBuf,
}

/// Build a fresh app + database in a unique temp directory.
#[allow(dead_code)]
pub async fn test_app() -> TestApp {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("open-drive-stream5-test-{nanos}"));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("test.db");
    let archive_dir = dir.join("archive");
    let mut vars = HashMap::new();
    vars.insert(
        "OPEN_DRIVE_DATABASE_URL".to_string(),
        format!("sqlite://{}", db_path.display()),
    );
    vars.insert(
        "OPEN_DRIVE_SECRET_KEY".to_string(),
        "test-only-secret-key".to_string(),
    );
    vars.insert(
        "OPEN_DRIVE_ACTIVITY_ARCHIVE_DIR".to_string(),
        archive_dir.display().to_string(),
    );
    let config = Config::from_map(&vars).expect("test config must load");
    let db = Db::connect(&config).await.expect("migrations must apply");
    let state = AppState::new(
        Arc::new(config),
        db.clone(),
        LocalBlobStore::new(dir.join("blobs")),
    );
    let app: Router<AppState> = Router::new()
        .nest(
            "/v1",
            Router::new()
                .merge(shares_routes(state.clone()))
                .merge(comments_routes(state.clone()))
                .merge(favorites_routes(state.clone()))
                .merge(activity_routes(state.clone())),
        )
        // The public share-embed routes live outside both API
        // prefixes, like in production (`app::build_router`).
        .merge(shares_public_routes(state.clone()));
    let app = app
        .layer(axum::middleware::from_fn(test_auth_middleware))
        .with_state(state);
    TestApp { app, db, dir }
}

/// Seed one user. `role` is `user` or `admin`.
pub async fn seed_user(db: &Db, id: &str, email: &str, display_name: &str, role: &str) {
    let now_ms = now_epoch_ms();
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, display_name, role, created_at, updated_at) \
         VALUES (?, ?, 'test-only-hash', ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(email)
    .bind(display_name)
    .bind(role)
    .bind(now_ms)
    .bind(now_ms)
    .execute(db.pool())
    .await
    .expect("seed user");
}

/// Seed one folder owned by `owner_id`.
pub async fn seed_folder(db: &Db, id: &str, owner_id: &str, name: &str) {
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

/// Seed one file in `folder_id`, owned by `owner_id`.
pub async fn seed_file(db: &Db, id: &str, folder_id: &str, owner_id: &str, name: &str) {
    let now_ms = now_epoch_ms();
    sqlx::query(
        "INSERT INTO files (id, folder_id, owner_id, name, category, is_deleted, created_at, updated_at) \
         VALUES (?, ?, ?, ?, 'other', 0, ?, ?)",
    )
    .bind(id)
    .bind(folder_id)
    .bind(owner_id)
    .bind(name)
    .bind(now_ms)
    .bind(now_ms)
    .execute(db.pool())
    .await
    .expect("seed file");
}

/// Standard fixture: an owner, an admin, another user, one folder and
/// two files owned by the owner.
pub async fn seed_fixture(db: &Db) {
    seed_user(db, "user-owner", "owner@example.com", "owner", "user").await;
    seed_user(db, "user-admin", "admin@example.com", "admin", "admin").await;
    seed_user(db, "user-other", "other@example.com", "other", "user").await;
    seed_folder(db, "folder-1", "user-owner", "Documents").await;
    seed_file(db, "file-1", "folder-1", "user-owner", "report.pdf").await;
    seed_file(db, "file-2", "folder-1", "user-owner", "photo.jpg").await;
}

/// One HTTP call against the test app. `user` is `(user_id, is_admin)`;
/// `None` means unauthenticated. Returns status + parsed JSON body
/// (or `Value::Null` for an empty body).
///
/// Shared harness: some suites use [`call_raw`] (headers/status)
/// instead, so this helper carries the same `#[allow(dead_code)]` as
/// the other subset-used helpers below.
#[allow(dead_code)]
pub async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    user: Option<(&str, bool)>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _headers, bytes) = call_raw(app, method, uri, user, body, &[]).await;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("response body must be JSON")
    };
    (status, value)
}

/// Like [`call`], but returns the raw bytes and headers (for exports).
pub async fn call_raw(
    app: &Router,
    method: Method,
    uri: &str,
    user: Option<(&str, bool)>,
    body: Option<Value>,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some((user_id, is_admin)) = user {
        builder = builder.header("x-test-user-id", user_id);
        if is_admin {
            builder = builder.header("x-test-admin", "true");
        }
    }
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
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

/// Count activity events of one type (optionally for one target id).
#[allow(dead_code)]
pub async fn count_events(db: &Db, event_type: &str, target_id: Option<&str>) -> i64 {
    match target_id {
        Some(target_id) => sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_events WHERE event_type = ? AND target_id = ?",
        )
        .bind(event_type)
        .bind(target_id)
        .fetch_one(db.pool())
        .await
        .expect("count events"),
        None => sqlx::query_scalar("SELECT COUNT(*) FROM activity_events WHERE event_type = ?")
            .bind(event_type)
            .fetch_one(db.pool())
            .await
            .expect("count events"),
    }
}
