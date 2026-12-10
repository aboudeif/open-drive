//! Integration tests for CSRF protection (Phase 1, item 1.9).
//!
//! The production router ([`open_drive::app::build_router`]) layered
//! with the test-only auth middleware outermost — the same harness as
//! `api_v1.rs` — so the CSRF middleware runs exactly as production
//! wires it. The test middleware simulates the auth method via
//! `x-test-auth-method` (`session` for cookie callers, default
//! `api_jwt` for explicit-credential callers); the double-submit
//! cookie/header pair is sent as plain headers.
//!
//! A second harness (no test middleware, real auth) proves the
//! end-to-end flow: register mints the CSRF cookie, a cookie
//! mutation without the token is 403, with the token it succeeds,
//! a Bearer caller needs no token, and logout clears the cookie.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::http::{HeaderMap, Method, StatusCode, header};
use common::{call_raw, seed_fixture};
use open_drive::app::build_router;
use open_drive::routes::auth::test_auth_middleware;
use open_drive::state::AppState;
use open_drive_core::config::Config;
use open_drive_core::db::Db;
use open_drive_core::storage::LocalBlobStore;
use serde_json::{Value, json};

/// A well-formed double-submit token (64 hex chars).
const TOKEN_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// A different well-formed token (for the mismatch case).
const TOKEN_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct CsrfApp {
    app: Router,
    db: Db,
    #[allow(dead_code)]
    dir: PathBuf,
}

async fn test_app() -> CsrfApp {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("open-drive-csrf-test-{nanos}"));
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
    let app = build_router(state).layer(axum::middleware::from_fn(test_auth_middleware));
    CsrfApp { app, db, dir }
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

/// Extra headers simulating a cookie-authenticated caller: the
/// `x-test-auth-method: session` marker plus an optional CSRF
/// cookie/header pair. The caller keeps the owned strings alive; the
/// test user itself travels via the `user` argument of [`call_json`].
fn session_extra<'a>(cookie: Option<&'a str>, token: Option<&'a str>) -> Vec<(&'a str, &'a str)> {
    let mut headers = vec![("x-test-auth-method", "session")];
    if let Some(cookie) = cookie {
        headers.push(("cookie", cookie));
    }
    if let Some(token) = token {
        headers.push(("x-csrf-token", token));
    }
    headers
}

const SESSION_USER: Option<(&str, bool)> = Some(("user-owner", false));

fn folder_body(name: &str) -> Value {
    json!({ "kind": "folder", "name": name })
}

#[tokio::test]
async fn cookie_mutation_without_token_is_403_csrf_failed() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, _headers, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        SESSION_USER,
        Some(folder_body("no-token")),
        &session_extra(None, None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "csrf_failed");
    // No detail is leaked: the message is the code itself.
    assert_eq!(body["error"]["message"], "csrf_failed");
}

#[tokio::test]
async fn cookie_mutation_with_matching_token_succeeds() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let cookie = format!("open_drive_csrf={TOKEN_A}");
    let (status, _headers, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        SESSION_USER,
        Some(folder_body("with-token")),
        &session_extra(Some(&cookie), Some(TOKEN_A)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    assert_eq!(body["data"]["name"], "with-token");
}

#[tokio::test]
async fn mismatched_token_and_header_without_cookie_are_403() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // Cookie A, header B: mismatch.
    let cookie = format!("open_drive_csrf={TOKEN_A}");
    let (status, _headers, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        SESSION_USER,
        Some(folder_body("mismatch")),
        &session_extra(Some(&cookie), Some(TOKEN_B)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "csrf_failed");
    // Header with no cookie at all.
    let (status, _headers, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        SESSION_USER,
        Some(folder_body("header-only")),
        &session_extra(None, Some(TOKEN_A)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "csrf_failed");
    // Cookie with no header at all.
    let (status, _headers, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        SESSION_USER,
        Some(folder_body("cookie-only")),
        &session_extra(Some(&cookie), None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "csrf_failed");
}

#[tokio::test]
async fn safe_method_needs_no_token_and_mints_a_cookie() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, headers, _body) = call_json(
        &app.app,
        Method::GET,
        "/api/v1/nodes",
        SESSION_USER,
        None,
        &session_extra(None, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The response mints a fresh CSRF cookie for the next mutation.
    let set_cookie = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("open_drive_csrf="))
        .expect("safe GET must mint a CSRF cookie")
        .to_string();
    let token = set_cookie
        .strip_prefix("open_drive_csrf=")
        .expect("cookie prefix")
        .split(';')
        .next()
        .expect("cookie value");
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    // The minted token works for a mutation right away.
    let cookie = format!("open_drive_csrf={token}");
    let (status, _headers, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        SESSION_USER,
        Some(folder_body("minted-token")),
        &session_extra(Some(&cookie), Some(token)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
}

#[tokio::test]
async fn bearer_mutation_needs_no_token() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // The default test-auth method is `api_jwt` (an explicit Bearer
    // caller): a mutation with no CSRF pair succeeds.
    let (status, _headers, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        SESSION_USER,
        Some(folder_body("bearer-folder")),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
}

#[tokio::test]
async fn explicit_credential_exempts_a_cookie_caller() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    // A session caller that ALSO presents an API key is treated as
    // explicitly authenticated (the auth layer prefers the cookie,
    // but the header proves the caller is not a confused deputy).
    let mut extra = session_extra(None, None);
    extra.push(("x-api-key", "odk_test-key"));
    let (status, _headers, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        SESSION_USER,
        Some(folder_body("key-folder")),
        &extra,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
}

#[tokio::test]
async fn api_v1_envelope_wraps_the_csrf_error() {
    let app = test_app().await;
    seed_fixture(&app.db).await;
    let (status, _headers, body) = call_json(
        &app.app,
        Method::POST,
        "/api/v1/folders",
        SESSION_USER,
        Some(json!({ "name": "no-token-v1" })),
        &session_extra(None, None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "csrf_failed");
    assert!(body["error"]["request_id"].is_string());
}

// ---------------------------------------------------------------------------
// End-to-end through the real auth layer (no test middleware)
// ---------------------------------------------------------------------------

/// The value of the named cookie in the response's `Set-Cookie`
/// headers, if present.
fn set_cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| {
            value
                .split(';')
                .next()
                .and_then(|first| first.strip_prefix(&format!("{name}=")))
                .filter(|token| !token.is_empty())
                .map(str::to_string)
        })
}

/// Whether the response clears the named cookie (`Max-Age=0`).
fn clears_cookie(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.starts_with(&format!("{name}=;")) && value.contains("Max-Age=0"))
}

/// A test app built from the real production router with NO test
/// middleware: only real auth (session cookie / Bearer JWT) applies.
/// Used by the end-to-end CSRF test below.
async fn real_test_app() -> (Router, PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("open-drive-csrf-real-test-{nanos}"));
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
    let state = AppState::new(config, db, LocalBlobStore::new(dir.join("blobs")));
    (build_router(state), dir)
}

#[tokio::test]
async fn real_register_issues_csrf_cookie_and_login_flow_enforces_it() {
    let (app, _dir) = real_test_app().await;
    let (status, headers, body) = call_json(
        &app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "email": "csrf@example.com",
            "password": "correct-horse-battery-staple",
            "display_name": "Csrf",
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    let session = set_cookie_value(&headers, "open_drive_session")
        .expect("register must set a session cookie");
    let csrf =
        set_cookie_value(&headers, "open_drive_csrf").expect("register must set a CSRF cookie");
    assert_eq!(csrf.len(), 64);
    let cookie_hdr = format!("open_drive_session={session}; open_drive_csrf={csrf}");
    let api_jwt = body["data"]["access_token"]
        .as_str()
        .expect("register must return an API JWT")
        .to_string();

    // Cookie mutation without the token: 403.
    let (status, _headers, body) = call_json(
        &app,
        Method::POST,
        "/api/v1/folders",
        None,
        Some(folder_body("real-no-token")),
        &[("cookie", cookie_hdr.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "csrf_failed");

    // Same request with the token: 201.
    let (status, _headers, body) = call_json(
        &app,
        Method::POST,
        "/api/v1/folders",
        None,
        Some(folder_body("real-with-token")),
        &[
            ("cookie", cookie_hdr.as_str()),
            ("x-csrf-token", csrf.as_str()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");

    // A Bearer caller needs no token even with the cookie present.
    let auth_hdr = format!("Bearer {api_jwt}");
    let (status, _headers, body) = call_json(
        &app,
        Method::POST,
        "/api/v1/folders",
        None,
        Some(folder_body("real-bearer")),
        &[
            ("cookie", cookie_hdr.as_str()),
            ("authorization", auth_hdr.as_str()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");

    // Logout clears both cookies.
    let (status, headers, _body) = call_json(
        &app,
        Method::POST,
        "/api/v1/auth/logout",
        None,
        None,
        &[
            ("cookie", cookie_hdr.as_str()),
            ("x-csrf-token", csrf.as_str()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(clears_cookie(&headers, "open_drive_session"));
    assert!(clears_cookie(&headers, "open_drive_csrf"));
}
