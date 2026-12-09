//! Double-submit-cookie CSRF protection (Phase 1, item 1.9; doc 10
//! §9: "Protect against CSRF if cookie authentication is used").
//!
//! The session cookie is an ambient credential: a browser sends it
//! with any request to this origin, including one triggered by an
//! attacker's page. Bearer JWTs and API keys are not ambient — a page
//! cannot attach them without script access to the secret — so they
//! are never CSRF-checked. The rule is therefore:
//!
//! * Safe methods (`GET`/`HEAD`/`OPTIONS`) are never challenged.
//! * A mutation is challenged **only** when the caller authenticated
//!   with the session cookie **and** carries no explicit credential
//!   (`Authorization: Bearer …` or `X-API-Key`). A request carrying
//!   both a session cookie and an explicit credential is treated as
//!   explicitly authenticated: the auth layer prefers the cookie, but
//!   the presence of the header proves the caller is not a confused
//!   deputy (a cross-site page cannot set those headers without a
//!   CORS preflight the server would refuse).
//! * A challenged mutation must carry `X-CSRF-Token` equal to the
//!   `open_drive_csrf` cookie (double-submit). The token is a random
//!   32-byte value, hex-encoded; it is set at login/registration
//!   (see `routes::auth_api`) and refreshed by this middleware
//!   whenever a cookie-authenticated request arrives without a
//!   well-formed one — including on the 403 response itself, so a
//!   client with a stale session can read the fresh cookie and retry.
//!   The cookie is deliberately NOT `HttpOnly`: the frontend fetch
//!   layer reads it from `document.cookie` and echoes it in the
//!   header. The token is not a secret and is never logged.
//! * A missing/mismatched token is `403` with the stable code
//!   `csrf_failed` ([`AppError::CsrfFailed`]); a missing token and a
//!   wrong token are indistinguishable to the caller.
//!
//! The middleware layers on the `/v1` and `/api/v1` nests in
//! `app::build_router`, inside the envelope middleware (so a `/api/v1`
//! rejection is enveloped) and outside the route handlers — it runs
//! after the auth middleware inserts `CurrentUser`, which is what
//! carries the auth method. Unauthenticated requests (no
//! `CurrentUser`) pass through: the handler answers 401 itself.
//! The public share routes live under the same nests, so a logged-in
//! user unlocking/uploading to a share is challenged the same way;
//! anonymous share flows carry no session cookie and pass through.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use open_drive_core::auth::generate_token_hex;
use open_drive_core::config::{CSRF_COOKIE_NAME, CSRF_HEADER_NAME, CSRF_TOKEN_BYTES};
use open_drive_core::error::AppError;
use open_drive_core::services::auth_service::AuthMethod;

use super::auth::CurrentUser;
use super::auth_api::cookie_secure;
use crate::state::AppState;

/// Length of a hex-encoded CSRF token (two chars per random byte).
const CSRF_TOKEN_HEX_LEN: usize = CSRF_TOKEN_BYTES * 2;

/// Cookie attributes for the CSRF cookie (shared by the set/clear
/// builders): `Path=/`, `SameSite=Lax` like the session cookie,
/// `Max-Age` matching the session lifetime, `Secure` only when the
/// public URL is `https`. No `HttpOnly` — the frontend must read it.
const CSRF_COOKIE_PATH_ATTRIBUTE: &str = "Path=/";
const CSRF_COOKIE_SAME_SITE_ATTRIBUTE: &str = "SameSite=Lax";
const CSRF_COOKIE_SECURE_ATTRIBUTE: &str = "Secure";

/// Mint a fresh random CSRF token.
pub fn generate_csrf_token() -> String {
    generate_token_hex(CSRF_TOKEN_BYTES)
}

/// Whether `token` has the shape of a minted token: 64 hex chars.
/// A malformed cookie is treated as absent (a fresh token is minted).
fn token_is_well_formed(token: &str) -> bool {
    token.len() == CSRF_TOKEN_HEX_LEN && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Constant-time equality for two token strings (no early exit on the
/// first differing byte, so a mismatch leaks nothing about position).
fn tokens_equal(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// The CSRF cookie value from the request `Cookie` header, if present
/// (same parsing pattern as the session-cookie helper in
/// `routes::auth_api`).
fn csrf_cookie_from_headers(headers: &HeaderMap) -> Option<String> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some(token) = part.strip_prefix(&format!("{CSRF_COOKIE_NAME}="))
            && !token.is_empty()
        {
            return Some(token.to_string());
        }
    }
    None
}

/// The `X-CSRF-Token` header value, if present and non-empty.
fn csrf_token_from_headers(headers: &HeaderMap) -> Option<String> {
    headers
        .get(CSRF_HEADER_NAME)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Whether the request carries an explicit (non-ambient) credential:
/// a Bearer token or an API key. Such requests are never CSRF-checked,
/// even when a session cookie is also present.
fn has_explicit_credential(headers: &HeaderMap) -> bool {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("Bearer "));
    let api_key = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| !value.is_empty());
    bearer || api_key
}

/// A `Set-Cookie` value that installs the CSRF cookie.
pub fn set_csrf_cookie(state: &AppState, token: &str) -> Result<HeaderValue, AppError> {
    let mut cookie = format!(
        "{CSRF_COOKIE_NAME}={token}; {CSRF_COOKIE_PATH_ATTRIBUTE}; \
         {CSRF_COOKIE_SAME_SITE_ATTRIBUTE}; Max-Age={}",
        state.config.session_expiry_secs
    );
    if cookie_secure(state) {
        cookie.push_str(&format!("; {CSRF_COOKIE_SECURE_ATTRIBUTE}"));
    }
    HeaderValue::from_str(&cookie).map_err(|_| AppError::Internal)
}

/// A `Set-Cookie` value that clears the CSRF cookie.
pub fn clear_csrf_cookie(state: &AppState) -> Result<HeaderValue, AppError> {
    let mut cookie = format!(
        "{CSRF_COOKIE_NAME}=; {CSRF_COOKIE_PATH_ATTRIBUTE}; \
         {CSRF_COOKIE_SAME_SITE_ATTRIBUTE}; Max-Age=0"
    );
    if cookie_secure(state) {
        cookie.push_str(&format!("; {CSRF_COOKIE_SECURE_ATTRIBUTE}"));
    }
    HeaderValue::from_str(&cookie).map_err(|_| AppError::Internal)
}

/// The CSRF middleware (see the module docs). Wired in
/// `app::build_router` with `middleware::from_fn_with_state`.
pub async fn csrf_middleware(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers().clone();
    let Some(user) = request.extensions().get::<CurrentUser>().cloned() else {
        // Unauthenticated: no ambient credential to protect. The
        // handler answers 401 itself.
        return next.run(request).await;
    };
    if user.method != AuthMethod::Session || has_explicit_credential(&headers) {
        // Bearer / API-key callers (or a session caller that also
        // presents an explicit credential) are never challenged.
        return next.run(request).await;
    }
    let cookie_token = csrf_cookie_from_headers(&headers);
    let cookie_valid = cookie_token.as_deref().is_some_and(token_is_well_formed);
    if request.method() == Method::GET
        || request.method() == Method::HEAD
        || request.method() == Method::OPTIONS
    {
        // Safe methods are never challenged; a missing or malformed
        // cookie is minted on the response so the next mutation can
        // send it (this is what heals a session created before CSRF
        // landed, on the app's startup `GET /v1/users/me`).
        let mut response = next.run(request).await;
        if !cookie_valid && let Ok(cookie) = set_csrf_cookie(&state, &generate_csrf_token()) {
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
        return response;
    }
    // State-changing request from a cookie-authenticated caller: the
    // header must equal the cookie.
    let header_token = csrf_token_from_headers(&headers);
    let valid = match (&cookie_token, &header_token) {
        (Some(cookie), Some(header)) => {
            token_is_well_formed(cookie) && tokens_equal(cookie, header)
        }
        _ => false,
    };
    if valid {
        return next.run(request).await;
    }
    // Reject with a fresh cookie on the response, so the client can
    // read it and retry the mutation with a valid token.
    let mut response = AppError::CsrfFailed.into_response();
    if let Ok(cookie) = set_csrf_cookie(&state, &generate_csrf_token()) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_compare_in_constant_time_shape() {
        assert!(tokens_equal("aabbcc", "aabbcc"));
        assert!(!tokens_equal("aabbcc", "aabbcd"));
        assert!(!tokens_equal("aabbcc", "aabb"));
        // Empty tokens compare equal, but are never valid: the
        // well-formedness check rejects them before comparison.
        assert!(tokens_equal("", ""));
        assert!(!token_is_well_formed(""));
    }

    #[test]
    fn minted_tokens_are_well_formed() {
        let token = generate_csrf_token();
        assert!(token_is_well_formed(&token));
        assert_eq!(token.len(), CSRF_TOKEN_HEX_LEN);
        assert!(!token_is_well_formed("not-hex!!"));
        assert!(!token_is_well_formed(
            &"ab".repeat(CSRF_TOKEN_HEX_LEN / 2 - 1)
        ));
    }

    #[test]
    fn csrf_cookie_is_parsed_from_a_multi_cookie_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static(
                "open_drive_session=abc123; open_drive_csrf=deadbeef; other=x",
            ),
        );
        assert_eq!(
            csrf_cookie_from_headers(&headers).as_deref(),
            Some("deadbeef")
        );
        let mut bare = HeaderMap::new();
        bare.insert(
            header::COOKIE,
            HeaderValue::from_static("open_drive_session=abc123"),
        );
        assert_eq!(csrf_cookie_from_headers(&bare), None);
    }

    #[test]
    fn explicit_credentials_are_detected() {
        let mut headers = HeaderMap::new();
        assert!(!has_explicit_credential(&headers));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer token-123"),
        );
        assert!(has_explicit_credential(&headers));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic dXNlcjpwYXNz"),
        );
        assert!(!has_explicit_credential(&headers));
        headers.insert("x-api-key", HeaderValue::from_static("odk_test"));
        assert!(has_explicit_credential(&headers));
    }
}
