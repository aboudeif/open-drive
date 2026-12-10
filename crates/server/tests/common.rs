//! Shared harness for the integration tests.
//!
//! Seed + call helpers over a real SQLite file with the full migration
//! set applied. The suites build their own apps (the production router
//! in `api_v1`/`csrf_api`/`rate_limit_api`, the Stream 4 harness in
//! `stream4_common`); this module only supplies the database seeding
//! and the HTTP-call helpers.
//!
//! Authentication in the production-router suites is supplied by the
//! test-only middleware (`routes::auth::test_auth_middleware`), which
//! reads `x-test-user-id` / `x-test-admin` headers and inserts a
//! `CurrentUser`. Production routing never mounts that middleware —
//! Stream 2's auth layer inserts the same extension type instead.
//!
//! (Phase 1, Batch 6 deleted the Stream 5 `test_app` that mounted the
//! shares/comments/favorites/activity routes under the legacy `/v1`
//! prefix, with the suites that used it.)

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use open_drive_core::db::{Db, now_epoch_ms};
use serde_json::Value;
use tower::ServiceExt;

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
