//! Integration tests for the auth stream (doc 02 AC1, AC25): real
//! axum router + real SQLite (full migrations), no mocks.
//!
//! The router under test is `auth_api::routes` with state applied —
//! the coordinator's `app.rs` merge only adds the same router to the
//! production tree, so these tests do not depend on that merge having
//! happened yet. They DO depend on the merge snippets (core `lib.rs`
//! `pub mod services`, `config.rs` constants, `state.rs` rate-limiter
//! field) being applied — CI runs them after assembly.
//!
//! A probe route exercises the auth middleware contract Stream 5
//! relies on: a valid credential inserts `CurrentUser` into request
//! extensions; without one the extractor answers 401.

#[path = "../src/state.rs"]
mod state;

#[path = "../src/routes/auth.rs"]
mod auth;

#[path = "../src/routes/auth_api.rs"]
mod auth_api;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::middleware;
use axum::routing::get;
use serde_json::{Value, json};
use tower::ServiceExt;

use open_drive_core::config::Config;
use open_drive_core::db::{Db, now_epoch_ms};
use open_drive_core::storage::LocalBlobStore;
use state::AppState;

/// Test-only probe handler: proves the auth middleware inserted
/// `CurrentUser` (the Stream 5 contract).
async fn probe(user: auth::CurrentUser) -> Json<Value> {
    Json(json!({ "user_id": user.id, "is_admin": user.is_admin }))
}

/// Build state backed by a fresh temp SQLite file (unique per call so
/// tests can run in parallel) with the full migration set applied.
async fn test_state() -> AppState {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let tag = format!("open-drive-auth-test-{}-{nanos}", std::process::id());
    let db_path = std::env::temp_dir().join(format!("{tag}.db"));
    let blob_path = std::env::temp_dir().join(format!("{tag}-blobs"));
    let mut vars = HashMap::new();
    vars.insert(
        "OPEN_DRIVE_SECRET_KEY".to_string(),
        "test-only-secret-key".to_string(),
    );
    vars.insert(
        "OPEN_DRIVE_DATABASE_URL".to_string(),
        format!("sqlite://{}", db_path.display()),
    );
    let config = Arc::new(Config::from_map(&vars).expect("test config"));
    let db = Db::connect(&config).await.expect("migrations must run");
    AppState::new(config, db, LocalBlobStore::new(PathBuf::from(blob_path)))
}

/// The app under test: the auth router plus the probe route behind the
/// auth middleware.
async fn test_app() -> (Router, AppState) {
    let state = test_state().await;
    let probe_router: Router<AppState> =
        Router::new()
            .route("/probe", get(probe))
            .layer(middleware::from_fn_with_state(
                state.clone(),
                auth_api::auth_middleware,
            ));
    let app = auth_api::routes(state.clone())
        .merge(probe_router)
        .with_state(state.clone());
    (app, state)
}

/// One request against the app. Returns (status, JSON body, headers).
async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = if let Some(body) = body {
        request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_string(&body).expect("serialise body"),
            ))
            .expect("request")
    } else {
        request.body(Body::empty()).expect("request")
    };
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("handler must respond");
    let status = response.status();
    let response_headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let value: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("response body must be JSON")
    };
    (status, value, response_headers)
}

/// The raw session token from a `Set-Cookie` response header.
fn session_cookie(headers: &axum::http::HeaderMap) -> Option<String> {
    let set_cookie = headers.get(header::SET_COOKIE)?.to_str().ok()?;
    let first = set_cookie.split(';').next()?;
    let token = first.strip_prefix("open_drive_session=")?;
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// Register a user and return (session cookie value, API JWT, user id).
async fn registered(app: &Router) -> (String, String, String) {
    let (status, body, headers) = call(
        app,
        "POST",
        "/v1/auth/register",
        Some(json!({
            "email": "ada@example.com",
            "password": "correct-horse-battery-staple",
            "display_name": "Ada",
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "register body: {body}");
    let cookie = session_cookie(&headers).expect("register must set a session cookie");
    let token = body["access_token"]
        .as_str()
        .expect("register must return an API JWT")
        .to_string();
    let user_id = body["user"]["id"]
        .as_str()
        .expect("register must return a user id")
        .to_string();
    (cookie, token, user_id)
}

/// A `Cookie` header value carrying `cookie`.
fn cookie_header(cookie: &str) -> String {
    format!("open_drive_session={cookie}")
}

/// Insert a folder owned by `owner_id` directly (folder creation is
/// Stream 3's endpoint; the auth tests only need a folder id).
async fn insert_folder(state: &AppState, owner_id: &str) -> String {
    let folder_id = open_drive_core::Id::new().to_string();
    let now_ms = now_epoch_ms();
    sqlx::query(
        "INSERT INTO folders (id, parent_id, owner_id, name, created_at, updated_at) \
         VALUES (?, NULL, ?, 'test-folder', ?, ?)",
    )
    .bind(&folder_id)
    .bind(owner_id)
    .bind(now_ms)
    .bind(now_ms)
    .execute(state.db.pool())
    .await
    .expect("folder insert must work");
    folder_id
}

#[tokio::test]
async fn register_login_logout_flow() {
    let (app, _state) = test_app().await;
    let (cookie, _token, user_id) = registered(&app).await;
    let cookie_hdr = cookie_header(&cookie);

    // The session cookie authenticates GET /v1/users/me.
    let (status, body, _) = call(
        &app,
        "GET",
        "/v1/users/me",
        None,
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "me body: {body}");
    assert_eq!(body["user"]["id"].as_str(), Some(user_id.as_str()));

    // The middleware also sees the cookie: the probe route resolves.
    let (status, body, _) = call(
        &app,
        "GET",
        "/probe",
        None,
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "probe body: {body}");
    assert_eq!(body["user_id"].as_str(), Some(user_id.as_str()));
    assert_eq!(body["is_admin"].as_bool(), Some(false));

    // No credential at all: the probe extractor answers 401.
    let (status, _, _) = call(&app, "GET", "/probe", None, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Logout revokes the session server-side and clears the cookie.
    let (status, _, headers) = call(
        &app,
        "POST",
        "/v1/auth/logout",
        None,
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        headers
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("Max-Age=0"))
    );

    // The old cookie no longer authenticates.
    let (status, _, _) = call(
        &app,
        "GET",
        "/v1/users/me",
        None,
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Login again with the password; a fresh session works.
    let (status, body, headers) = call(
        &app,
        "POST",
        "/v1/auth/login",
        Some(json!({
            "email": "ada@example.com",
            "password": "correct-horse-battery-staple",
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login body: {body}");
    assert!(session_cookie(&headers).is_some());
    assert!(
        body["access_token"]
            .as_str()
            .is_some_and(|token| !token.is_empty())
    );
}

#[tokio::test]
async fn wrong_password_rejected_rate_limited_and_logged() {
    let (app, state) = test_app().await;
    registered(&app).await;
    // Five wrong passwords: 401 each (the configured budget).
    for _ in 0..5 {
        let (status, body, _) = call(
            &app,
            "POST",
            "/v1/auth/login",
            Some(json!({
                "email": "ada@example.com",
                "password": "wrong-password",
            })),
            &[("x-forwarded-for", "203.0.113.7")],
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    }
    // Sixth: 429.
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/auth/login",
        Some(json!({
            "email": "ada@example.com",
            "password": "wrong-password",
        })),
        &[("x-forwarded-for", "203.0.113.7")],
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "body: {body}");
    // The failures are in the activity log (FR-A4, FR-L2).
    let failures: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM activity_events WHERE event_type = 'auth.login_failure'",
    )
    .fetch_one(state.db.pool())
    .await
    .expect("count failures");
    assert!(
        failures >= 5,
        "expected at least 5 failure events, got {failures}"
    );
}

#[tokio::test]
async fn register_validation_and_duplicate_email() {
    let (app, _state) = test_app().await;
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/auth/register",
        Some(json!({ "email": "not-an-email", "password": "correct-horse-battery-staple" })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/auth/register",
        Some(json!({ "email": "a@example.com", "password": "short" })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    registered(&app).await;
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/auth/register",
        Some(json!({ "email": "ada@example.com", "password": "correct-horse-battery-staple" })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
}

#[tokio::test]
async fn jwt_auth_works_and_upload_jwt_is_rejected_for_user_endpoints() {
    let (app, state) = test_app().await;
    let (cookie, api_jwt, user_id) = registered(&app).await;
    let cookie_hdr = cookie_header(&cookie);
    let bearer = format!("Bearer {api_jwt}");

    // The login API JWT authenticates as the user.
    let (status, body, _) = call(
        &app,
        "GET",
        "/v1/users/me",
        None,
        &[("authorization", bearer.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["user"]["id"].as_str(), Some(user_id.as_str()));

    // Mint an upload JWT from an API key, then try it as a user token.
    let folder_id = insert_folder(&state, &user_id).await;
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/api-keys",
        Some(json!({ "scopes": ["files:write"] })),
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    let raw_key = body["api_key"]["key"]
        .as_str()
        .expect("creation must return the key")
        .to_string();
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/tokens/upload",
        Some(json!({ "folder_id": folder_id })),
        &[("x-api-key", raw_key.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let upload_token = body["token"].as_str().expect("mint must return a token");
    assert_eq!(body["expires_in_secs"].as_u64(), Some(600));
    // Kind separation: an upload JWT must NOT authenticate as a user.
    let upload_bearer = format!("Bearer {upload_token}");
    let (status, _, _) = call(
        &app,
        "GET",
        "/v1/users/me",
        None,
        &[("authorization", upload_bearer.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn api_key_create_list_revoke_and_mint() {
    let (app, state) = test_app().await;
    let (cookie, _token, user_id) = registered(&app).await;
    let cookie_hdr = cookie_header(&cookie);
    let folder_id = insert_folder(&state, &user_id).await;

    // Create: the raw key appears exactly once, in this response.
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/api-keys",
        Some(json!({
            "name": "CI key",
            "scopes": ["files:read", "files:write"],
            "origins": ["https://example.com"],
        })),
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    let raw_key = body["api_key"]["key"]
        .as_str()
        .expect("creation must return the key")
        .to_string();
    assert!(raw_key.starts_with("odk_"));
    let key_id = body["api_key"]["id"]
        .as_str()
        .expect("creation must return an id")
        .to_string();

    // List: the key is never revealed.
    let (status, body, _) = call(
        &app,
        "GET",
        "/v1/api-keys",
        None,
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["items"].as_array().expect("items").len(), 1);
    assert_eq!(body["items"][0]["name"].as_str(), Some("CI key"));
    assert!(body["items"][0].get("key").is_none());
    assert!(
        !serde_json::to_string(&body)
            .expect("serialise")
            .contains(&raw_key)
    );

    // Mint with the key: works.
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/tokens/upload",
        Some(json!({ "folder_id": folder_id, "lifetime_secs": 60 })),
        &[("x-api-key", raw_key.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    // A 60-second request clamps to the 5-minute FR-E4 floor.
    assert_eq!(body["expires_in_secs"].as_u64(), Some(300));
    assert_eq!(body["folder_id"].as_str(), Some(folder_id.as_str()));

    // Minting with a session cookie instead of a key: 401.
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/tokens/upload",
        Some(json!({ "folder_id": folder_id })),
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Revoke, then the key no longer mints.
    let (status, _, _) = call(
        &app,
        "DELETE",
        &format!("/v1/api-keys/{key_id}"),
        None,
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/tokens/upload",
        Some(json!({ "folder_id": folder_id })),
        &[("x-api-key", raw_key.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn change_password_flow() {
    let (app, _state) = test_app().await;
    let (cookie, _token, _user_id) = registered(&app).await;
    let cookie_hdr = cookie_header(&cookie);

    // Wrong current password: 401.
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/auth/change-password",
        Some(json!({ "current_password": "not-it", "new_password": "new-password-123" })),
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Right current password: 200, and the old password stops working.
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/auth/change-password",
        Some(json!({ "current_password": "correct-horse-battery-staple", "new_password": "new-password-123" })),
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/auth/login",
        Some(json!({ "email": "ada@example.com", "password": "correct-horse-battery-staple" })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/auth/login",
        Some(json!({ "email": "ada@example.com", "password": "new-password-123" })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn patch_me_and_quota() {
    let (app, _state) = test_app().await;
    let (cookie, _token, _user_id) = registered(&app).await;
    let cookie_hdr = cookie_header(&cookie);

    let (status, body, _) = call(
        &app,
        "PATCH",
        "/v1/users/me",
        Some(json!({
            "display_name": "Ada Lovelace",
            "compression_preset": "maximum",
            "settings": { "jpeg_quality": 80 },
        })),
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["user"]["display_name"].as_str(), Some("Ada Lovelace"));
    assert_eq!(body["user"]["compression_preset"].as_str(), Some("maximum"));
    assert_eq!(body["user"]["settings"]["jpeg_quality"].as_u64(), Some(80));

    let (status, body, _) = call(
        &app,
        "GET",
        "/v1/users/me/quota",
        None,
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["quota"]["used_bytes"].as_u64(), Some(0));
    assert_eq!(body["quota"]["versions_bytes"].as_u64(), Some(0));
    assert_eq!(body["quota"]["unlimited"].as_bool(), Some(true));
}

#[tokio::test]
async fn full_api_key_never_appears_outside_the_creation_response() {
    let (app, _state) = test_app().await;
    let (cookie, api_jwt, _user_id) = registered(&app).await;
    let cookie_hdr = cookie_header(&cookie);
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/api-keys",
        Some(json!({ "scopes": ["files:read"] })),
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    let raw_key = body["api_key"]["key"]
        .as_str()
        .expect("creation must return the key")
        .to_string();

    // Every other response body must not contain the raw key (AC25).
    for (method, uri) in [
        ("GET", "/v1/users/me"),
        ("GET", "/v1/users/me/quota"),
        ("GET", "/v1/api-keys"),
    ] {
        let (status, body, _) =
            call(&app, method, uri, None, &[("cookie", cookie_hdr.as_str())]).await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        assert!(
            !serde_json::to_string(&body)
                .expect("serialise")
                .contains(&raw_key),
            "{method} {uri} leaked the API key"
        );
    }
    // The login response does not contain it either.
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/auth/login",
        Some(json!({
            "email": "ada@example.com",
            "password": "correct-horse-battery-staple",
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        !serde_json::to_string(&body)
            .expect("serialise")
            .contains(&raw_key)
    );
    assert!(!api_jwt.contains(&raw_key));
}
