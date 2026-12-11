//! Per-user rate-limit enforcement for upload creation and search
//! (Phase 1, item 1.10; doc 10 §9: "Rate-limit authentication,
//! search, and upload-session creation").
//!
//! The limits are the named constants in `config.rs` — upload
//! creation `UPLOAD_CREATE_RATE_LIMIT_MAX` per
//! `UPLOAD_CREATE_RATE_LIMIT_WINDOW_SECS` (60/hour), search
//! `SEARCH_RATE_LIMIT_MAX_ATTEMPTS` per
//! `SEARCH_RATE_LIMIT_WINDOW_SECS` (120/minute) — enforced per user
//! against the shared `AppState::api_rate_limiter` (a separate
//! instance from the auth limiter, so API budgets and login budgets
//! never interfere). The key is the user id, so the limit follows
//! the caller across auth methods: a tus creation counts whether it
//! arrived with a session cookie, an API JWT, an API key, or a minted
//! upload JWT (the tus handler resolves the caller first, then
//! checks); a multipart upload counts for the authenticated user
//! only — the anonymous share file-drop path (`upload_multipart_as`)
//! is a different product surface and is not counted here.
//!
//! Enforcement lives in the handlers, not in middleware, so it
//! applies wherever the handler runs: `routes::tus::create_handler`
//! (tus creation), `routes::files::upload_multipart_handler`
//! (multipart upload),
//! `routes::search::search_handler`, `routes::account::lookup_user_handler`
//! (email lookup, on the search budget), and
//! `routes::classifications::put_handler` (list writes, on their own
//! key at the search budget). A limited request is answered
//! `429` with the existing `rate_limited` code and a `Retry-After`
//! header (seconds until the oldest attempt leaves the window).
//! Successful requests are recorded before the operation runs, so a
//! request that then fails validation still consumed its budget —
//! the request was made, and the budget is per request, not per
//! success.

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use open_drive_core::config::{
    SEARCH_RATE_LIMIT_MAX_ATTEMPTS, SEARCH_RATE_LIMIT_WINDOW_SECS, UPLOAD_CREATE_RATE_LIMIT_MAX,
    UPLOAD_CREATE_RATE_LIMIT_WINDOW_SECS,
};
use open_drive_core::services::auth_service::{
    classifications_rate_limit_key, search_rate_limit_key, upload_create_rate_limit_key,
};

use crate::state::AppState;

/// Check the upload-create budget for `user_id`. Returns
/// `Some(retry_after_secs)` when the caller is limited (nothing
/// recorded), `None` when the attempt was recorded and the caller may
/// proceed.
pub fn check_upload_create(state: &AppState, user_id: &str) -> Option<u64> {
    let key = upload_create_rate_limit_key(user_id);
    if state.api_rate_limiter.try_acquire(
        &key,
        UPLOAD_CREATE_RATE_LIMIT_MAX,
        UPLOAD_CREATE_RATE_LIMIT_WINDOW_SECS,
    ) {
        None
    } else {
        Some(
            state
                .api_rate_limiter
                .retry_after_secs(&key, UPLOAD_CREATE_RATE_LIMIT_WINDOW_SECS),
        )
    }
}

/// Check the search budget for `user_id`. Same contract as
/// [`check_upload_create`].
pub fn check_search(state: &AppState, user_id: &str) -> Option<u64> {
    let key = search_rate_limit_key(user_id);
    if state.api_rate_limiter.try_acquire(
        &key,
        SEARCH_RATE_LIMIT_MAX_ATTEMPTS,
        SEARCH_RATE_LIMIT_WINDOW_SECS,
    ) {
        None
    } else {
        Some(
            state
                .api_rate_limiter
                .retry_after_secs(&key, SEARCH_RATE_LIMIT_WINDOW_SECS),
        )
    }
}

/// Check the classification-list write budget for `user_id`
/// (review-fix item 1): the search budget (120/minute), on its own
/// key — no other settings write is rate-limited in this codebase,
/// so the search budget is the closest existing rule, and a separate
/// key keeps list edits from consuming the search budget.
pub fn check_classifications(state: &AppState, user_id: &str) -> Option<u64> {
    let key = classifications_rate_limit_key(user_id);
    if state.api_rate_limiter.try_acquire(
        &key,
        SEARCH_RATE_LIMIT_MAX_ATTEMPTS,
        SEARCH_RATE_LIMIT_WINDOW_SECS,
    ) {
        None
    } else {
        Some(
            state
                .api_rate_limiter
                .retry_after_secs(&key, SEARCH_RATE_LIMIT_WINDOW_SECS),
        )
    }
}

/// A `429` response with a `Retry-After` hint and the standard
/// `rate_limited` error body. The `/api/v1` envelope middleware
/// re-wraps the JSON body; the header survives it.
pub fn rate_limited_response(retry_after_secs: u64) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        header::RETRY_AFTER,
        HeaderValue::from_str(&retry_after_secs.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("1")),
    );
    (
        StatusCode::TOO_MANY_REQUESTS,
        headers,
        Json(json!({ "code": "rate_limited", "message": "rate_limited" })),
    )
        .into_response()
}
