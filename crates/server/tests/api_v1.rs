//! Integration tests for the `/api/v1` mount (Phase 1, Batches 1 +
//! 1.5): envelope, node move/path, single activity event,
//! own shares list, download attachment, favorites ordering,
//! node sort, and search params — plus the Batch 1.5 resource
//! renames: `/nodes`, `/folders`, `/trash`, `/me`, `/auth/session`,
//! the `/files/{id}/download` alias, and proof that the old
//! `/api/v1/files…` / `/api/v1/users/me` paths no longer exist —
//! plus the Batch 2 typed settings, typed compression settings,
//! used-only storage usage, the `png_level` validation fix, and the
//! `keep_original` removal. Batch 6 deleted the legacy `/v1` mount
//! (atomic cutover, no alias): former `/v1…` paths answer 404
//! (see `api_v1_legacy_prefix_returns_404`).
//!
//! Unlike the other suites, which merge individual route modules,
//! this suite drives the REAL production router
//! ([`open_drive::app::build_router`]) layered with the test-only
//! auth middleware outermost — so the envelope middleware and the
//! `/api/v1`-only routes are exercised exactly as production wires
//! them.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use common::{call, call_raw, seed_file, seed_fixture, seed_user};
use open_drive::app::build_router;
use open_drive::routes::auth::test_auth_middleware;
use open_drive::state::AppState;
use open_drive_core::config::{Config, DEFAULT_QUOTA_BYTES};
use open_drive_core::db::Db;
use open_drive_core::storage::LocalBlobStore;
use serde_json::{Value, json};
use tower::ServiceExt;

const OWNER: Option<(&str, bool)> = Some(("user-owner", false));
const OTHER: Option<(&str, bool)> = Some(("user-other", false));

/// A test app built from the real production router, plus its
/// database and temp dir (kept alive by the test).
struct ApiV1App {
    app: Router,
    db: Db,
    #[allow(dead_code)]
    dir: PathBuf,
}

async fn test_app() -> ApiV1App {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("open-drive-api-v1-test-{nanos}"));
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
    // The production router carries the permissive production auth
    // middleware; the test middleware layers OUTERMOST so it runs
    // first and inserts `CurrentUser`, which the production layer
    // leaves intact when no real credential is present.
    let app = build_router(state).layer(axum::middleware::from_fn(test_auth_middleware));
    ApiV1App { app, db, dir }
}

/// One multipart upload call (single `file` field) against the real
/// router, to `uri` (`/api/v1/files` for the multipart upload).
/// Returns the created file's id.
async fn upload_file_to(
    app: &Router,
    user: &str,
    uri: &str,
    filename: &str,
    content: &[u8],
) -> String {
    let boundary = "api-v1-test-boundary";
    let mut body: Vec<u8> = Vec::new();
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
        .expect("upload request");
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("app must respond");
    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&bytes).expect("upload body must be JSON");
    // The /api/v1 mount envelopes the created file under `data`.
    let file = value.get("data").unwrap_or(&value);
    file["id"].as_str().expect("uploaded file id").to_string()
}

/// Multipart upload to `/api/v1/files`.
async fn upload_file(app: &Router, user: &str, filename: &str, content: &[u8]) -> String {
    upload_file_to(app, user, "/api/v1/files", filename, content).await
}

#[tokio::test]
async fn api_v1_envelopes_success() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    let (status, body) = call(&app.app, Method::GET, "/api/v1/nodes", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.get("data").is_some(),
        "envelope must carry data: {body}"
    );
    assert!(body["data"].is_array(), "list data is the items array");
    assert!(
        body["meta"]["request_id"].is_string(),
        "meta carries request_id: {body}"
    );
    assert!(
        body["meta"]["next_page_token"].is_string() || body["meta"]["next_page_token"].is_null()
    );

    // The request id is echoed as a response header.
    let (status, headers, _) = call_raw(
        &app.app,
        Method::GET,
        "/api/v1/nodes",
        OWNER,
        None,
        &[("x-request-id", "test-request-1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok()),
        Some("test-request-1"),
    );
}

#[tokio::test]
async fn api_v1_envelopes_errors_with_details_for_validation() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/nodes/does-not-exist",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
    assert!(body["error"]["request_id"].is_string());

    // A validation failure carries details.detail under /api/v1.
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/nodes?sort=bogus",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "validation_failed");
    assert_eq!(body["error"]["details"]["detail"], "list.invalid_sort");
}

/// The legacy `/v1` prefix is gone (Phase 1, Batch 6 — atomic
/// cutover, no alias). Every former `/v1…` path answers 404 with the
/// bare standard error body — never the SPA fallback (`index.html`,
/// or the `frontend_not_built` placeholder when the frontend is not
/// built) and never a 500. The bare prefix itself 404s too.
#[tokio::test]
async fn api_v1_legacy_prefix_returns_404() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    for (method, uri) in [
        (Method::GET, "/v1"),
        (Method::GET, "/v1/files"),
        (Method::GET, "/v1/files/file-1"),
        (Method::POST, "/v1/files"),
        (Method::GET, "/v1/users/me"),
        (Method::GET, "/v1/users/me/quota"),
        (Method::POST, "/v1/auth/login"),
        (Method::POST, "/v1/auth/register"),
        (Method::GET, "/v1/search?q=report"),
        (Method::POST, "/v1/uploads"),
        (Method::GET, "/v1/uploads/some-id"),
        (Method::POST, "/v1/shares"),
        (Method::GET, "/v1/activity"),
        (Method::GET, "/v1/favorites"),
    ] {
        let (status, _, bytes) = call_raw(&app.app, method, uri, OWNER, None, &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        let body: Value =
            serde_json::from_slice(&bytes).expect("legacy-prefix 404 body must be JSON");
        assert_eq!(body["code"], "not_found", "{uri}: {body}");
        assert!(
            body.get("data").is_none() && body.get("error").is_none(),
            "legacy 404 is the bare error body, not enveloped: {uri}: {body}"
        );
    }
}

#[tokio::test]
async fn api_v1_move_and_path() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    // file-1 lives in folder-1; move it to the root folder.
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/nodes/file-1/move",
        OWNER,
        Some(json!({ "parent_id": null, "base_version": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["id"], "file-1");
    assert_eq!(body["data"]["kind"], "file");

    // The breadcrumb is root first, the node itself last.
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/nodes/file-1/path",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let segments = body["data"].as_array().expect("path segments");
    assert_eq!(segments.len(), 2, "{body}");
    assert_eq!(segments[0]["kind"], "folder");
    assert_eq!(segments[1]["id"], "file-1");
    assert_eq!(segments[1]["kind"], "file");

    // A move without the parent_id key is a validation failure.
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/nodes/file-1/move",
        OWNER,
        Some(json!({ "base_version": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["details"]["detail"], "node.invalid_move");

    // Another owner's node is not found (no existence oracle).
    let (status, _) = call(
        &app.app,
        Method::GET,
        "/api/v1/nodes/file-1/path",
        OTHER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn api_v1_activity_single_and_category_filter() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    // Favoriting writes a file.favorited event.
    let (status, _) = call(
        &app.app,
        Method::PUT,
        "/api/v1/files/file-1/favorite",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, page) = call(
        &app.app,
        Method::GET,
        "/api/v1/activity?category=file",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let rows = page["data"].as_array().expect("activity rows");
    assert!(!rows.is_empty(), "category=file must find the event");
    let event_id = rows[0]["id"].as_str().expect("event id").to_string();

    let (status, body) = call(
        &app.app,
        Method::GET,
        &format!("/api/v1/activity/{event_id}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["id"], event_id);

    // Another user cannot read the owner's event.
    let (status, _) = call(
        &app.app,
        Method::GET,
        &format!("/api/v1/activity/{event_id}"),
        OTHER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An unrelated category finds nothing.
    let (status, page) = call(
        &app.app,
        Method::GET,
        "/api/v1/activity?category=sharing",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["data"].as_array().expect("rows").len(), 0);
}

#[tokio::test]
async fn api_v1_shares_list_is_own_links_only() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    let (status, created) = call(
        &app.app,
        Method::POST,
        "/api/v1/shares",
        OWNER,
        Some(json!({ "file_id": "file-1", "role": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    // The other user shares a file they own, so their link must not
    // appear in the owner's list.
    seed_file(&app.db, "file-3", "folder-1", "user-other", "other.txt").await;
    let (status, other_created) = call(
        &app.app,
        Method::POST,
        "/api/v1/shares",
        OTHER,
        Some(json!({ "file_id": "file-3", "role": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{other_created}");

    let (status, body) = call(&app.app, Method::GET, "/api/v1/shares", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["data"].as_array().expect("own shares");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["item_name"], "report.pdf");
    assert_eq!(items[0]["item_kind"], "file");
    assert!(items[0]["token"].is_string());

    // The former `/v1/shares` path is gone with the `/v1` mount
    // (Phase 1, Batch 6): 404, not 405.
    let (status, _) = call(&app.app, Method::GET, "/v1/shares", OWNER, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn api_v1_download_attachment_vs_inline() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let file_id = upload_file(&app.app, "user-owner", "hello.txt", b"hello world").await;

    // Inline (no param): no Content-Disposition header, body is the bytes.
    let (status, headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/api/v1/files/{file_id}/content"),
        OWNER,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("content-disposition").is_none());
    assert_eq!(bytes, b"hello world");

    // Download: attachment with the file name.
    let (status, headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/api/v1/files/{file_id}/content?download=1"),
        OWNER,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let disposition = headers
        .get("content-disposition")
        .and_then(|value| value.to_str().ok())
        .expect("attachment disposition");
    assert!(disposition.starts_with("attachment;"), "{disposition}");
    assert!(disposition.contains("hello.txt"), "{disposition}");
    assert_eq!(bytes, b"hello world");

    // The attachment body passes through the envelope unwrapped.
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert!(value.is_null() || value.get("data").is_none());
}

#[tokio::test]
async fn api_v1_favorites_order_is_newest_first() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    for file in ["file-1", "file-2"] {
        let (status, _) = call(
            &app.app,
            Method::PUT,
            &format!("/api/v1/files/{file}/favorite"),
            OWNER,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    let (status, body) = call(&app.app, Method::GET, "/api/v1/favorites", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["data"].as_array().expect("favorites");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], "file-2", "newest favorite first: {body}");
    assert_eq!(items[1]["id"], "file-1");
    assert_eq!(items[0]["is_favorite"], true);
}

#[tokio::test]
async fn api_v1_folder_favorites_appear_in_favorites_list() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    // Create a folder and favorite it.
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        OWNER,
        Some(json!({ "kind": "folder", "name": "Projects" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let folder_id = body["data"]["id"].as_str().expect("folder id").to_string();
    let (status, _) = call(
        &app.app,
        Method::PUT,
        &format!("/api/v1/folders/{folder_id}/favorite"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // The folder surfaces on the first favorites page, favorited.
    let (status, body) = call(&app.app, Method::GET, "/api/v1/favorites", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["data"].as_array().expect("favorites");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["id"], folder_id);
    assert_eq!(items[0]["kind"], "folder");
    assert_eq!(items[0]["is_favorite"], true);

    // Unfavorite: the folder leaves the list.
    let (status, _) = call(
        &app.app,
        Method::DELETE,
        &format!("/api/v1/folders/{folder_id}/favorite"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&app.app, Method::GET, "/api/v1/favorites", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"].as_array().expect("favorites").len(), 0);
}

#[tokio::test]
async fn api_v1_nodes_sort_and_dto_enrichment() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/nodes?sort=name&order=asc",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["data"].as_array().expect("files");
    let names: Vec<&str> = items
        .iter()
        .map(|item| item["name"].as_str().expect("name"))
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "name asc: {names:?}");

    // DTO enrichment on the list items.
    let file = items
        .iter()
        .find(|item| item["id"] == "file-1")
        .expect("file-1 in list");
    assert_eq!(file["kind"], "file");
    assert!(
        file["capabilities"]["can_download"]
            .as_bool()
            .unwrap_or(false)
    );

    // The seeded folder-1 is the caller's root folder (the earliest
    // top-level folder), so it is not listed as its own child; its
    // enrichment is checked via the single-item endpoint instead.
    let (status, body) = call(&app.app, Method::GET, "/api/v1/nodes/folder-1", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let folder = &body["data"];
    assert_eq!(folder["kind"], "folder");
    assert!(folder["child_count"].as_i64().unwrap_or(-1) >= 2);
    assert!(folder["size_bytes"].is_number());
}

#[tokio::test]
async fn api_v1_search_params_are_validated() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    // Folder scope without a parent is a validation failure.
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/search?q=report&scope=folder",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["error"]["details"]["detail"],
        "search.folder_scope_requires_parent"
    );

    // scope=all with a parent_id is a validation failure.
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/search?q=report&scope=all&parent_id=folder-1",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["error"]["details"]["detail"],
        "search.parent_id_requires_folder_scope"
    );

    // An unknown scope is a validation failure.
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/search?q=report&scope=everywhere",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["details"]["detail"], "search.invalid_scope");
}

#[tokio::test]
async fn api_v1_tus_location_uses_api_prefix() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    let (status, response_headers, bytes) = call_raw(
        &app.app,
        Method::POST,
        "/api/v1/uploads",
        OWNER,
        None,
        &[
            ("tus-resumable", "1.0.0"),
            ("upload-length", "5"),
            // `filename <base64>`; creation requires a filename.
            ("upload-metadata", "filename aGVsbG8udHh0"),
        ],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let location = response_headers
        .get("location")
        .and_then(|value| value.to_str().ok())
        .expect("tus Location");
    assert!(
        location.contains("/api/v1/uploads/"),
        "Location must use the /api/v1 prefix: {location}"
    );
}

/// A registered user's credentials as a browser would hold them:
/// the combined `Cookie` header value (session + CSRF cookies) and
/// the CSRF token to send as `X-CSRF-Token` on mutations (Phase 1,
/// item 1.9: a cookie-authenticated mutation without the token is
/// 403 `csrf_failed`, so session tests must behave like the real
/// frontend and send it).
struct SessionAuth {
    cookie: String,
    csrf_token: String,
}

/// Build a [`SessionAuth`] from a register/login response's
/// `Set-Cookie` headers (one per cookie).
fn session_auth_from_headers(headers: &HeaderMap) -> SessionAuth {
    let mut session_pair = None;
    let mut csrf_pair = None;
    for value in headers.get_all("set-cookie") {
        let value = value.to_str().expect("Set-Cookie must be ASCII");
        let pair = value.split(';').next().expect("cookie pair");
        if pair.starts_with("open_drive_session=") {
            session_pair = Some(pair.to_string());
        } else if pair.starts_with("open_drive_csrf=") {
            csrf_pair = Some(pair.to_string());
        }
    }
    let session_pair = session_pair.expect("register must set a session cookie");
    let csrf_pair = csrf_pair.expect("register must set a CSRF cookie");
    let csrf_token = csrf_pair
        .strip_prefix("open_drive_csrf=")
        .expect("csrf pair prefix")
        .to_string();
    SessionAuth {
        cookie: format!("{session_pair}; {csrf_pair}"),
        csrf_token,
    }
}

/// Register a fresh user through the real `/api/v1/auth/register`
/// flow and return their [`SessionAuth`] for later calls.
async fn register_session_cookie(app: &Router, email: &str) -> SessionAuth {
    let (status, headers, bytes) = call_raw(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "email": email,
            "password": "correct-horse-battery-staple",
            "display_name": "Test User",
        })),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    session_auth_from_headers(&headers)
}

#[tokio::test]
async fn api_v1_nodes_rename_and_old_files_paths_are_gone() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    // List + single item live at /nodes now.
    let (status, body) = call(&app.app, Method::GET, "/api/v1/nodes", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["data"].as_array().expect("nodes");
    assert!(items.iter().any(|item| item["id"] == "file-1"), "{body}");
    let (status, body) = call(&app.app, Method::GET, "/api/v1/nodes/file-1", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["kind"], "file");

    // Rename through /nodes (the seeded file's metadata version is 1,
    // as in the Batch 1 move test).
    let (status, body) = call(
        &app.app,
        Method::PATCH,
        "/api/v1/nodes/file-1",
        OWNER,
        Some(json!({ "name": "renamed.pdf", "base_version": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["name"], "renamed.pdf");

    // Trash through /nodes, then the node is gone from the live list.
    // (A real uploaded file: the seeded rows have no version, so
    // `trash_file` — which writes a delete-marker version — refuses
    // them with 409. Uploaded files have a current version.)
    let uploaded = upload_file_to(
        &app.app,
        "user-owner",
        "/api/v1/files",
        "trash-me.txt",
        b"x",
    )
    .await;
    let (status, _) = call(
        &app.app,
        Method::DELETE,
        &format!("/api/v1/nodes/{uploaded}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &app.app,
        Method::GET,
        &format!("/api/v1/nodes/{uploaded}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The old /api/v1/files… paths no longer exist: the /api/v1
    // fallback answers 404 with the enveloped error body. The one
    // exception is `GET /api/v1/files` itself: `POST /files` still
    // exists on that path (multipart upload), so a GET is 405
    // (method not allowed), not 404.
    for (method, uri, expected) in [
        (
            Method::GET,
            "/api/v1/files".to_string(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::GET,
            "/api/v1/files/file-1".to_string(),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::PATCH,
            "/api/v1/files/file-1".to_string(),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::DELETE,
            "/api/v1/files/file-1".to_string(),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/api/v1/files/file-1/restore".to_string(),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (status, _, bytes) = call_raw(&app.app, method, &uri, OWNER, None, &[]).await;
        assert_eq!(status, expected, "{uri}");
        if expected == StatusCode::NOT_FOUND {
            let body: Value = serde_json::from_slice(&bytes).expect("fallback body must be JSON");
            assert_eq!(body["error"]["code"], "not_found", "{uri}: {body}");
        }
    }
}

#[tokio::test]
async fn api_v1_folders_create_and_files_upload_split() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    // Dedicated folder creation under /api/v1.
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        OWNER,
        Some(json!({ "kind": "folder", "name": "Projects" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["data"]["kind"], "folder");
    assert_eq!(body["data"]["name"], "Projects");
    assert!(body["data"]["parent_id"].is_string());

    // A duplicate name under the same parent is a conflict.
    let (status, _) = call(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        OWNER,
        Some(json!({ "kind": "folder", "name": "Projects" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A payload that does not describe a folder is rejected.
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        OWNER,
        Some(json!({ "name": "NoKind" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "validation_failed");

    // The same folder JSON sent to POST /api/v1/files is rejected:
    // that route is multipart upload only now.
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/files",
        OWNER,
        Some(json!({ "kind": "folder", "name": "NotHere" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "validation_failed");

    // Multipart upload still works under /api/v1/files (enveloped).
    let file_id = upload_file_to(
        &app.app,
        "user-owner",
        "/api/v1/files",
        "api-file.txt",
        b"api",
    )
    .await;
    let (status, body) = call(
        &app.app,
        Method::GET,
        &format!("/api/v1/nodes/{file_id}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["name"], "api-file.txt");
}

#[tokio::test]
async fn api_v1_trash_routes() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // A real uploaded file (root parent): the seeded rows have no
    // version, so `trash_file` — which writes a delete-marker version
    // — refuses them with 409. Uploaded files have a current version.
    let file_id = upload_file_to(
        &app.app,
        "user-owner",
        "/api/v1/files",
        "trash-me.txt",
        b"x",
    )
    .await;

    // Trash it through /nodes.
    let (status, _) = call(
        &app.app,
        Method::DELETE,
        &format!("/api/v1/nodes/{file_id}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // The trash view is per-parent: it shows at the root…
    let (status, body) = call(&app.app, Method::GET, "/api/v1/trash", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["data"].as_array().expect("trash items");
    assert!(items.iter().any(|item| item["id"] == file_id), "{body}");

    // …but not under an unrelated folder. (folder-1 IS the owner's
    // root folder — the earliest top-level folder — so it cannot serve
    // as the "other parent" here; a fresh child folder can.)
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        OWNER,
        Some(json!({ "kind": "folder", "name": "Elsewhere" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let elsewhere = body["data"]["id"].as_str().expect("folder id").to_string();
    let (status, body) = call(
        &app.app,
        Method::GET,
        &format!("/api/v1/trash?parent_id={elsewhere}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["data"].as_array().expect("trash items");
    assert!(!items.iter().any(|item| item["id"] == file_id), "{body}");

    // The old restore path is gone (404 via the /api/v1 fallback).
    let (status, _) = call(
        &app.app,
        Method::POST,
        &format!("/api/v1/files/{file_id}/restore"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Restore through /trash; the node is live again.
    let (status, body) = call(
        &app.app,
        Method::POST,
        &format!("/api/v1/trash/{file_id}/restore"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["id"], file_id);
    let (status, _) = call(
        &app.app,
        Method::GET,
        &format!("/api/v1/nodes/{file_id}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Re-trash, then permanent delete is refused by the 30-day
    // retention gate (409), not by a missing route.
    let (status, _) = call(
        &app.app,
        Method::DELETE,
        &format!("/api/v1/nodes/{file_id}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(
        &app.app,
        Method::DELETE,
        &format!("/api/v1/trash/{file_id}"),
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // A live item cannot be permanently deleted through /trash.
    let (status, body) = call(
        &app.app,
        Method::DELETE,
        "/api/v1/trash/file-2",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["details"]["detail"], "file.not_trashed");

    // The same rule applies to the `?permanent=true` flag form on
    // `DELETE /nodes/{id}` (the removed `/v1/files` flag form is gone
    // with the `/v1` mount — Phase 1, Batch 6).
    let (status, body) = call(
        &app.app,
        Method::DELETE,
        "/api/v1/nodes/file-2?permanent=true",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["details"]["detail"], "file.not_trashed");
}

#[tokio::test]
async fn api_v1_me_and_session() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let session = register_session_cookie(&app.app, "me@example.com").await;

    // GET /me returns the typed profile: locale/theme as typed fields,
    // no opaque settings blob (Phase 1, item 1.2).
    let (status, _headers, body) = call_raw(
        &app.app,
        Method::GET,
        "/api/v1/me",
        None,
        None,
        &[
            ("cookie", session.cookie.as_str()),
            ("x-csrf-token", session.csrf_token.as_str()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: Value = serde_json::from_slice(&body).expect("me body must be JSON");
    assert_eq!(body["data"]["user"]["email"], "me@example.com");
    assert_eq!(body["data"]["user"]["locale"], "en");
    assert_eq!(body["data"]["user"]["theme"], "light");
    assert_eq!(body["data"]["user"]["compression_preset"], "balanced");
    assert!(body["data"]["user"].get("settings").is_none());
    assert!(body["data"]["user"].get("avatar").is_none());

    // PATCH /me updates the display name.
    let (status, _headers, body) = call_raw(
        &app.app,
        Method::PATCH,
        "/api/v1/me",
        None,
        Some(json!({ "display_name": "Renamed Owner" })),
        &[
            ("cookie", session.cookie.as_str()),
            ("x-csrf-token", session.csrf_token.as_str()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: Value = serde_json::from_slice(&body).expect("me body must be JSON");
    assert_eq!(body["data"]["user"]["display_name"], "Renamed Owner");

    // Session introspection: same caller, method + admin flag.
    let (status, _headers, body) = call_raw(
        &app.app,
        Method::GET,
        "/api/v1/auth/session",
        None,
        None,
        &[
            ("cookie", session.cookie.as_str()),
            ("x-csrf-token", session.csrf_token.as_str()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: Value = serde_json::from_slice(&body).expect("session body must be JSON");
    assert_eq!(body["data"]["method"], "session");
    assert_eq!(body["data"]["is_admin"], false);
    assert_eq!(body["data"]["user"]["email"], "me@example.com");

    // No credential at all is 401.
    let (status, _) = call(&app.app, Method::GET, "/api/v1/auth/session", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // The old profile path is gone under /api/v1 even authenticated.
    let (status, _, bytes) = call_raw(
        &app.app,
        Method::GET,
        "/api/v1/users/me",
        None,
        None,
        &[
            ("cookie", session.cookie.as_str()),
            ("x-csrf-token", session.csrf_token.as_str()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_slice(&bytes).expect("fallback body must be JSON");
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn api_v1_download_alias_forces_attachment() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let file_id = upload_file(&app.app, "user-owner", "hello.txt", b"hello world").await;

    // The alias always attaches, with no ?download flag needed.
    let (status, headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/api/v1/files/{file_id}/download"),
        OWNER,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let disposition = headers
        .get("content-disposition")
        .and_then(|value| value.to_str().ok())
        .expect("attachment disposition");
    assert!(disposition.starts_with("attachment;"), "{disposition}");
    assert!(disposition.contains("hello.txt"), "{disposition}");
    assert_eq!(bytes, b"hello world");

    // ?variant=original still applies on the alias.
    let (status, headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        &format!("/api/v1/files/{file_id}/download?variant=original"),
        OWNER,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("content-disposition").is_some());
    assert_eq!(bytes, b"hello world");

    // Another owner's file is not found (no existence oracle).
    let (status, _, _) = call_raw(
        &app.app,
        Method::GET,
        &format!("/api/v1/files/{file_id}/download"),
        OTHER,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// One authenticated JSON call with a session cookie (the `call`
/// helper only supports the test-user headers, which the account
/// endpoints do not accept — they need a real session). Sends the
/// CSRF token on every call, like the frontend fetch layer; it is
/// ignored on safe methods. Returns the status plus the parsed body.
async fn call_cookie(
    app: &Router,
    method: Method,
    uri: &str,
    session: &SessionAuth,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _headers, bytes) = call_raw(
        app,
        method,
        uri,
        None,
        body,
        &[
            ("cookie", session.cookie.as_str()),
            ("x-csrf-token", session.csrf_token.as_str()),
        ],
    )
    .await;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("response body must be JSON")
    };
    (status, value)
}

/// Register a fresh user through the real `/api/v1/auth/register`
/// flow and return their [`SessionAuth`] plus the user's id (the
/// multipart upload helper authenticates by test-user id, so storage
/// tests need the real id to upload as the registered user).
async fn register_user(app: &Router, email: &str) -> (SessionAuth, String) {
    let (status, headers, bytes) = call_raw(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "email": email,
            "password": "correct-horse-battery-staple",
            "display_name": "Test User",
        })),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let body: Value = serde_json::from_slice(&bytes).expect("register body must be JSON");
    let user_id = body["data"]["user"]["id"]
        .as_str()
        .expect("register must return a user id")
        .to_string();
    (session_auth_from_headers(&headers), user_id)
}
/// Assert a 422 whose enveloped `error.details.detail` names the field.
fn assert_field_error(body: &Value, detail: &str) {
    assert_eq!(body["error"]["code"], "validation_failed", "{body}");
    assert_eq!(body["error"]["details"]["detail"], detail, "{body}");
}

#[tokio::test]
async fn api_v1_settings_typed_get_patch_and_validation() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let session = register_session_cookie(&app.app, "settings@example.com").await;

    // Defaults for a new user: English, light theme, balanced preset.
    let (status, body) =
        call_cookie(&app.app, Method::GET, "/api/v1/settings", &session, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["settings"]["locale"], "en");
    assert_eq!(body["data"]["settings"]["theme"], "light");
    assert_eq!(body["data"]["settings"]["compression_preset"], "balanced");

    // A partial patch persists; a re-GET shows the new values.
    let (status, body) = call_cookie(
        &app.app,
        Method::PATCH,
        "/api/v1/settings",
        &session,
        Some(json!({ "locale": "ar", "theme": "dark" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["settings"]["locale"], "ar");
    assert_eq!(body["data"]["settings"]["theme"], "dark");
    assert_eq!(body["data"]["settings"]["compression_preset"], "balanced");
    let (status, body) =
        call_cookie(&app.app, Method::GET, "/api/v1/settings", &session, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["settings"]["locale"], "ar");
    assert_eq!(body["data"]["settings"]["theme"], "dark");

    // Invalid values are 422 with a field detail — never stored.
    for (patch, detail) in [
        (json!({ "locale": "xx" }), "settings.invalid_locale"),
        (json!({ "locale": "EN" }), "settings.invalid_locale"),
        (json!({ "theme": "neon" }), "settings.invalid_theme"),
        (
            json!({ "compression_preset": "ultra" }),
            "settings.invalid_compression_preset",
        ),
        (json!({ "locale": 5 }), "settings.invalid_locale"),
    ] {
        let (status, body) = call_cookie(
            &app.app,
            Method::PATCH,
            "/api/v1/settings",
            &session,
            Some(patch),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_field_error(&body, detail);
    }
    let (status, body) =
        call_cookie(&app.app, Method::GET, "/api/v1/settings", &session, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["settings"]["locale"], "ar");
    assert_eq!(body["data"]["settings"]["theme"], "dark");

    // keep_original is ignored on the typed settings endpoint
    // (review-fix item 11: it lives under PUT /settings/compression).
    let (status, body) = call_cookie(
        &app.app,
        Method::PATCH,
        "/api/v1/settings",
        &session,
        Some(json!({ "keep_original": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["settings"]["locale"], "ar");

    // FL-57: quota override — defaults to null (deployment default
    // applies) and editable; set, then reset to the default.
    let (status, body) =
        call_cookie(&app.app, Method::GET, "/api/v1/settings", &session, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["data"]["settings"]["quota_bytes"].is_null(), "{body}");
    assert_eq!(
        body["data"]["settings"]["quota_user_editable"], true,
        "{body}"
    );
    let (status, body) = call_cookie(
        &app.app,
        Method::PATCH,
        "/api/v1/settings",
        &session,
        Some(json!({ "quota_bytes": 1_073_741_824 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["settings"]["quota_bytes"], 1_073_741_824);
    let (status, body) = call_cookie(
        &app.app,
        Method::GET,
        "/api/v1/storage/usage",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["storage"]["total_bytes"], 1_073_741_824,
        "{body}"
    );
    // Zero is not a quota.
    let (status, body) = call_cookie(
        &app.app,
        Method::PATCH,
        "/api/v1/settings",
        &session,
        Some(json!({ "quota_bytes": 0 })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_field_error(&body, "settings.invalid_quota");
    // Reset to the default with explicit null.
    let (status, body) = call_cookie(
        &app.app,
        Method::PATCH,
        "/api/v1/settings",
        &session,
        Some(json!({ "quota_bytes": null })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["data"]["settings"]["quota_bytes"].is_null(), "{body}");
    let (status, body) = call_cookie(
        &app.app,
        Method::GET,
        "/api/v1/storage/usage",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["storage"]["total_bytes"], DEFAULT_QUOTA_BYTES,
        "{body}"
    );

    // No credential at all is 401.
    let (status, _) = call(&app.app, Method::GET, "/api/v1/settings", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn api_v1_me_typed_patch_and_keep_original_ignored() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let session = register_session_cookie(&app.app, "metyped@example.com").await;

    // PATCH /me sets the typed locale/theme and returns no blob.
    let (status, body) = call_cookie(
        &app.app,
        Method::PATCH,
        "/api/v1/me",
        &session,
        Some(json!({ "locale": "fr", "theme": "system" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["user"]["locale"], "fr");
    assert_eq!(body["data"]["user"]["theme"], "system");
    assert!(body["data"]["user"].get("settings").is_none());

    // keep_original is ignored on the typed profile (review-fix item
    // 11: it lives under PUT /settings/compression).
    let (status, body) = call_cookie(
        &app.app,
        Method::PATCH,
        "/api/v1/me",
        &session,
        Some(json!({ "keep_original": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["user"]["locale"], "fr");
}

#[tokio::test]
async fn api_v1_compression_settings_get_put_and_png_level_regression() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let session = register_session_cookie(&app.app, "compression@example.com").await;

    // Defaults are the balanced preset row: JPEG 85, PNG 2, strip on,
    // keep_original on (the preset row's value). Compression is
    // future-uploads-only, stated on the wire.
    let (status, body) = call_cookie(
        &app.app,
        Method::GET,
        "/api/v1/settings/compression",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["compression"]["preset"], "balanced");
    assert_eq!(body["data"]["compression"]["jpeg_quality"], 85);
    assert_eq!(body["data"]["compression"]["png_level"], 2);
    assert_eq!(body["data"]["compression"]["strip_metadata"], true);
    assert_eq!(body["data"]["compression"]["keep_original"], true);
    assert_eq!(body["data"]["compression"]["future_uploads_only"], true);

    // A partial PUT stores the overrides and returns the full settings.
    let (status, body) = call_cookie(
        &app.app,
        Method::PUT,
        "/api/v1/settings/compression",
        &session,
        Some(json!({ "jpeg_quality": 90, "png_level": 6, "strip_metadata": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["compression"]["preset"], "balanced");
    assert_eq!(body["data"]["compression"]["jpeg_quality"], 90);
    assert_eq!(body["data"]["compression"]["png_level"], 6);
    assert_eq!(body["data"]["compression"]["strip_metadata"], false);

    // Switching preset keeps the stored overrides (they win over the
    // preset row — the same rule the compression jobs already apply).
    let (status, body) = call_cookie(
        &app.app,
        Method::PUT,
        "/api/v1/settings/compression",
        &session,
        Some(json!({ "preset": "maximum" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["compression"]["preset"], "maximum");
    assert_eq!(body["data"]["compression"]["jpeg_quality"], 90);
    assert_eq!(body["data"]["compression"]["png_level"], 6);

    // A fresh user switching to Maximum gets the preset-row values.
    let session2 = register_session_cookie(&app.app, "compression2@example.com").await;
    let (status, body) = call_cookie(
        &app.app,
        Method::PUT,
        "/api/v1/settings/compression",
        &session2,
        Some(json!({ "preset": "maximum" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["compression"]["jpeg_quality"], 75);
    assert_eq!(body["data"]["compression"]["png_level"], 4);
    assert_eq!(body["data"]["compression"]["strip_metadata"], true);

    // Out-of-range / wrong-type values are 422 with a field detail.
    for (patch, detail) in [
        (json!({ "png_level": 99 }), "settings.invalid_png_level"),
        (json!({ "png_level": 7 }), "settings.invalid_png_level"),
        (
            json!({ "jpeg_quality": 10 }),
            "settings.invalid_jpeg_quality",
        ),
        (
            json!({ "jpeg_quality": 100 }),
            "settings.invalid_jpeg_quality",
        ),
        (
            json!({ "strip_metadata": "yes" }),
            "settings.invalid_strip_metadata",
        ),
        (
            json!({ "preset": "ultra" }),
            "settings.invalid_compression_preset",
        ),
    ] {
        let (status, body) = call_cookie(
            &app.app,
            Method::PUT,
            "/api/v1/settings/compression",
            &session,
            Some(patch),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_field_error(&body, detail);
    }

    // keep_original is stored again (review-fix item 11 reverses the
    // Phase 1 removal); a wrong type is 422 with a field detail.
    let (status, body) = call_cookie(
        &app.app,
        Method::PUT,
        "/api/v1/settings/compression",
        &session,
        Some(json!({ "keep_original": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["compression"]["keep_original"], false);
    let (status, body) = call_cookie(
        &app.app,
        Method::PUT,
        "/api/v1/settings/compression",
        &session,
        Some(json!({ "keep_original": "yes" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_field_error(&body, "settings.invalid_keep_original");

    // Item 1.11 regression: the removed legacy profile patch used to
    // store a `png_level` of 99 without any validation (the validator
    // checked only `png_optimization`). Both spellings are rejected
    // on the typed endpoint above (`PUT /api/v1/settings/compression`
    // validates `png_level`, and `png_optimization` is not a typed
    // field at all), so the loop above is the live regression cover.
}

#[tokio::test]
async fn api_v1_storage_usage_reports_used_vs_cap() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (session, user_id) = register_user(&app.app, "storage@example.com").await;

    // Empty drive: zero used, a calculated_at timestamp, and the
    // effective cap (FL-57: the 100 GB default for a user with no
    // stored override) plus the editable flag — but no plan field.
    let before_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_millis() as i64;
    let (status, body) = call_cookie(
        &app.app,
        Method::GET,
        "/api/v1/storage/usage",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let storage = &body["data"]["storage"];
    assert_eq!(storage["used_bytes"], 0);
    assert_eq!(storage["versions_bytes"], 0);
    assert_eq!(storage["by_category"]["image"], 0);
    assert_eq!(storage["by_category"]["video"], 0);
    assert_eq!(storage["by_category"]["audio"], 0);
    assert_eq!(storage["by_category"]["other"], 0);
    let calculated_at = storage["calculated_at"].as_i64().expect("calculated_at");
    assert!(calculated_at >= before_ms, "{body}");
    assert_eq!(storage["total_bytes"], DEFAULT_QUOTA_BYTES, "{body}");
    assert_eq!(storage["quota_user_editable"], true, "{body}");
    assert!(storage.get("plan").is_none(), "{body}");

    // One uploaded text file: live aggregate, categorised as other.
    upload_file(&app.app, &user_id, "hello.txt", b"hello world").await;
    let (status, body) = call_cookie(
        &app.app,
        Method::GET,
        "/api/v1/storage/usage",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let storage = &body["data"]["storage"];
    assert_eq!(storage["used_bytes"], 11);
    assert_eq!(storage["by_category"]["other"], 11);
    assert_eq!(storage["by_category"]["image"], 0);
    assert_eq!(storage["by_category"]["video"], 0);
    assert_eq!(storage["by_category"]["audio"], 0);

    // The replaced path is gone under /api/v1 — but /v1 keeps it.
    let (status, _headers, bytes) = call_raw(
        &app.app,
        Method::GET,
        "/api/v1/users/me/quota",
        None,
        None,
        &[
            ("cookie", session.cookie.as_str()),
            ("x-csrf-token", session.csrf_token.as_str()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_slice(&bytes).expect("fallback body must be JSON");
    assert_eq!(body["error"]["code"], "not_found");
    // The removed `/v1/users/me/quota` path is 404 (see
    // `api_v1_legacy_prefix_returns_404`); the used-only usage above
    // is its replacement.
}

/// Post one top-level comment as `user` and return its id.
async fn post_comment(
    app: &Router,
    user: Option<(&str, bool)>,
    file_id: &str,
    body: &str,
) -> String {
    let (status, value) = call(
        app,
        Method::POST,
        &format!("/api/v1/files/{file_id}/comments"),
        user,
        Some(json!({ "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value["data"]["id"]
        .as_str()
        .expect("created comment has an id")
        .to_string()
}

/// Pin one comment's `created_at` so the (created_at, id) ordering —
/// and therefore the marker/unread math — is deterministic: two
/// comments created in the same millisecond would otherwise tie and
/// order by random id.
async fn pin_comment_created_at(db: &Db, comment_id: &str, created_at: i64) {
    sqlx::query("UPDATE comments SET created_at = ? WHERE id = ?")
        .bind(created_at)
        .bind(comment_id)
        .execute(db.pool())
        .await
        .expect("pin comment created_at");
}

const ADMIN: Option<(&str, bool)> = Some(("user-admin", true));

/// Comments (audit 4c): the list resolves each author (display name,
/// else email), carries the caller's pre-read marker in `meta`, and
/// flags each comment `is_unread` against that marker; the avatar URL
/// appears once the author has an avatar set.
#[tokio::test]
async fn comments_author_resolved_unread_flag_and_meta_marker() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // A second author with a blank display name: the author label
    // must fall back to the email. Admin role so they can comment on
    // the owner's file.
    seed_user(&app.db, "user-noname", "noname@example.com", "", "admin").await;

    let c1 = post_comment(&app.app, OWNER, "file-1", "first").await;
    let c2 = post_comment(&app.app, Some(("user-noname", true)), "file-1", "second").await;
    // Deterministic ordering for the marker assertions below.
    pin_comment_created_at(&app.db, &c1, 1_764_000_000_000).await;
    pin_comment_created_at(&app.db, &c2, 1_764_000_001_000).await;

    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/files/file-1/comments?include_deleted=true",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Newest first: the no-name user's comment, then the owner's.
    // The owner's own new comment is newer than their absent marker,
    // so it reads as unread until the next listing advances it.
    assert_eq!(
        body["data"][0]["comment"]["author_name"],
        "noname@example.com"
    );
    assert!(body["data"][0]["comment"]["author_avatar_url"].is_null());
    assert_eq!(body["data"][0]["comment"]["is_unread"], true);
    assert_eq!(body["data"][1]["comment"]["author_name"], "owner");
    assert_eq!(body["data"][1]["comment"]["is_unread"], true);

    // First list for the admin: nothing read yet, so the meta marker
    // is null and every comment is unread.
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/files/file-1/comments?include_deleted=true",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["meta"]["unread_count"], 2);
    assert!(body["meta"]["last_read_comment_id"].is_null());
    let threads = body["data"].as_array().expect("threads");
    assert_eq!(threads.len(), 2);
    // Newest first; the email fallback labels the second author.
    assert_eq!(threads[0]["comment"]["id"], c2);
    assert_eq!(threads[0]["comment"]["author_name"], "noname@example.com");
    assert_eq!(threads[0]["comment"]["is_unread"], true);
    assert_eq!(threads[1]["comment"]["id"], c1);
    assert_eq!(threads[1]["comment"]["author_name"], "owner");
    assert_eq!(threads[1]["comment"]["is_unread"], true);

    // Second list: the first list advanced the marker to the newest
    // comment, so nothing is unread and the meta carries that marker.
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/files/file-1/comments?include_deleted=true",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["meta"]["unread_count"], 0);
    assert_eq!(body["meta"]["last_read_comment_id"], c2);
    assert_eq!(body["data"][0]["comment"]["is_unread"], false);
    assert_eq!(body["data"][1]["comment"]["is_unread"], false);

    // A third comment, plus an avatar on the owner: only the new
    // comment is unread, the meta marker is still the pre-read one,
    // and the avatar URL resolves to the per-user avatar route.
    let c3 = post_comment(&app.app, OWNER, "file-1", "third").await;
    pin_comment_created_at(&app.db, &c3, 1_764_000_002_000).await;
    // Well-formed 64-hex hash naming no blob bytes: the avatar route
    // 404s (missing bytes). A short hash would 422 at the blob store's
    // hash-shape check instead, which is not what this asserts.
    sqlx::query("UPDATE users SET avatar_blob_hash = '0000000000000000000000000000000000000000000000000000000000000000' WHERE id = 'user-owner'")
        .execute(app.db.pool())
        .await
        .expect("set owner avatar hash");
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/files/file-1/comments?include_deleted=true",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["meta"]["unread_count"], 1);
    assert_eq!(body["meta"]["last_read_comment_id"], c2);
    let threads = body["data"].as_array().expect("threads");
    assert_eq!(threads[0]["comment"]["id"], c3);
    assert_eq!(threads[0]["comment"]["is_unread"], true);
    assert_eq!(
        threads[0]["comment"]["author_avatar_url"],
        "/api/v1/users/user-owner/avatar"
    );
    assert_eq!(threads[1]["comment"]["is_unread"], false);
    assert_eq!(threads[2]["comment"]["is_unread"], false);

    // The per-user avatar route exists (404: the hash names no blob
    // bytes in this fixture).
    let (status, _) = call(
        &app.app,
        Method::GET,
        "/api/v1/users/user-owner/avatar",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // And a user with no avatar at all 404s the same way.
    let (status, _) = call(
        &app.app,
        Method::GET,
        "/api/v1/users/user-other/avatar",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Comments (audit 4c): `POST /api/v1/nodes/{id}/comments/mark-read`
/// advances the caller's marker forward only — marking an older
/// comment read leaves it unchanged — and 404s when the node or the
/// comment does not exist.
#[tokio::test]
async fn comments_mark_read_nodes_endpoint_advances_forward_only() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    let c1 = post_comment(&app.app, OWNER, "file-1", "first").await;
    let c2 = post_comment(&app.app, OWNER, "file-1", "second").await;
    pin_comment_created_at(&app.db, &c1, 1_764_000_000_000).await;
    pin_comment_created_at(&app.db, &c2, 1_764_000_001_000).await;

    // Mark the older comment read: the marker lands on it.
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/nodes/file-1/comments/mark-read",
        ADMIN,
        Some(json!({ "last_read_comment_id": c1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["ok"], true);

    // The list reports the pre-read marker (c1) and only the newer
    // comment as unread — and then advances the marker to c2.
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/files/file-1/comments?include_deleted=true",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["meta"]["last_read_comment_id"], c1);
    assert_eq!(body["meta"]["unread_count"], 1);
    assert_eq!(body["data"][0]["comment"]["id"], c2);
    assert_eq!(body["data"][0]["comment"]["is_unread"], true);
    assert_eq!(body["data"][1]["comment"]["id"], c1);
    assert_eq!(body["data"][1]["comment"]["is_unread"], false);

    // Marking the older comment again is a 200 that must NOT move
    // the marker backwards: the next list still reports c2.
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/nodes/file-1/comments/mark-read",
        ADMIN,
        Some(json!({ "last_read_comment_id": c1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/files/file-1/comments?include_deleted=true",
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["meta"]["last_read_comment_id"], c2);
    assert_eq!(body["meta"]["unread_count"], 0);

    // Unknown comment, unknown node, and a comment from another file
    // are all 404.
    let (status, _) = call(
        &app.app,
        Method::POST,
        "/api/v1/nodes/file-1/comments/mark-read",
        ADMIN,
        Some(json!({ "last_read_comment_id": "no-such-comment" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app.app,
        Method::POST,
        "/api/v1/nodes/no-such-file/comments/mark-read",
        ADMIN,
        Some(json!({ "last_read_comment_id": c2 })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app.app,
        Method::POST,
        "/api/v1/nodes/file-2/comments/mark-read",
        ADMIN,
        Some(json!({ "last_read_comment_id": c1 })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The legacy files-prefix mark-read route still works.
    let (status, body) = call(
        &app.app,
        Method::POST,
        "/api/v1/files/file-1/comments/read",
        ADMIN,
        Some(json!({ "last_read_comment_id": c2 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["ok"], true);
}
