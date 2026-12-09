//! Integration tests for the `/api/v1` mount (Phase 1, Batch 1):
//! envelope, dual mount, node move/path, single activity event,
//! own shares list, download attachment, favorites ordering,
//! files sort, and search params.
//!
//! Unlike the other suites, which merge individual route modules,
//! this suite drives the REAL production router
//! ([`open_drive::app::build_router`]) layered with the test-only
//! auth middleware outermost — so the envelope middleware, the dual
//! mount and the `/api/v1`-only routes are exercised exactly as
//! production wires them.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::{call, call_raw, seed_file, seed_fixture};
use open_drive::app::build_router;
use open_drive::routes::auth::test_auth_middleware;
use open_drive::state::AppState;
use open_drive_core::config::Config;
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

/// One multipart upload call (single `file` field), against the real
/// router. Returns the created file's id.
async fn upload_file(app: &Router, user: &str, filename: &str, content: &[u8]) -> String {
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
        .uri("/v1/files")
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
    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&bytes).expect("upload body must be JSON");
    value["id"].as_str().expect("uploaded file id").to_string()
}

#[tokio::test]
async fn api_v1_envelopes_success_and_v1_stays_bare() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    let (status, body) = call(&app.app, Method::GET, "/api/v1/files", OWNER, None).await;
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

    // The same call under /v1 keeps the old bare body.
    let (status, bare) = call(&app.app, Method::GET, "/v1/files", OWNER, None).await;
    assert_eq!(status, StatusCode::OK, "{bare}");
    assert!(bare.get("data").is_none(), "v1 must stay bare: {bare}");
    assert!(bare.get("items").is_some(), "v1 keeps items: {bare}");

    // The request id is echoed as a response header.
    let (status, headers, _) = call_raw(
        &app.app,
        Method::GET,
        "/api/v1/files",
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
        "/api/v1/files/does-not-exist",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
    assert!(body["error"]["request_id"].is_string());

    // /v1 keeps the bare error body (no request_id, no details).
    let (status, bare) = call(
        &app.app,
        Method::GET,
        "/v1/files/does-not-exist",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{bare}");
    assert_eq!(bare["code"], "not_found");
    assert!(bare.get("error").is_none());

    // A validation failure carries details.detail under /api/v1.
    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/files?sort=bogus",
        OWNER,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "validation_failed");
    assert_eq!(body["error"]["details"]["detail"], "list.invalid_sort");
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
        "/v1/files/file-1/favorite",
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
        "/v1/shares",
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
        "/v1/shares",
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

    // The list does not exist under /v1: GET on the POST-only
    // /v1/shares path is 405 (the path exists, the method does not).
    let (status, _) = call(&app.app, Method::GET, "/v1/shares", OWNER, None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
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
            &format!("/v1/files/{file}/favorite"),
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
async fn api_v1_files_sort_and_dto_enrichment() {
    let app = test_app().await;
    seed_fixture(&app.db).await;

    let (status, body) = call(
        &app.app,
        Method::GET,
        "/api/v1/files?sort=name&order=asc",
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
    let (status, body) = call(&app.app, Method::GET, "/api/v1/files/folder-1", OWNER, None).await;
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
