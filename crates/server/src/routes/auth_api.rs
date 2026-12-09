//! Auth API routes (doc 02 FR-A1–A5, FR-E3–E4; doc 03 §5) + the auth
//! middleware other streams build on.
//!
//! NOTE on the file name: `routes/auth.rs` is Stream 5's
//! authenticated-caller extraction module (`CurrentUser` extractor,
//! `request_meta`, test middleware) — this stream must not overwrite
//! it. These endpoints live here as `auth_api.rs` instead; the
//! coordinator merges this router at the top level (see the snippet in
//! `snippets/auth-app-rs.md`).
//!
//! Paths are FULL paths (`/v1/auth/login`, …), matching the live
//! convention of the other stream routers in this directory (e.g.
//! Stream 5's `shares.rs` registers `/v1/shares` and `/s/{token}`):
//! the coordinator merges routers at the top level and does NOT nest
//! them under `/v1` again.
//!
//! Handlers are thin: they parse the HTTP layer (headers, cookies,
//! JSON) and call
//! [`AuthService`](open_drive_core::services::auth_service::AuthService).
//! All business rules, hashing, JWTs and audit events live in the
//! service. Server messages are error codes only (foundation
//! `error.rs`, NFR-C2); no user-facing string is hardcoded here.
//!
//! [`auth_middleware`] is the layer Stream 5's `CurrentUser` extractor
//! reads: it verifies the session cookie / Bearer JWT / API key and,
//! when valid, inserts a [`CurrentUser`](super::auth::CurrentUser)
//! into request extensions. It is deliberately permissive — absent or
//! invalid credentials insert nothing (public handlers still work;
//! handlers that extract `CurrentUser` answer 401 themselves), so it
//! can sit on the whole API router.

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{delete, get, post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use open_drive_core::config::SESSION_COOKIE_NAME;
use open_drive_core::error::{AppError, AppResult};
use open_drive_core::services::auth_service::{
    ApiKeyCreated, AuthContext, AuthMethod, AuthService, CreateApiKeyParams, UpdateProfilePatch,
};
use open_drive_core::types::{PageParams, SortOrder};

use super::auth::CurrentUser;
use crate::state::AppState;

/// Cookie attributes for the session cookie (FR-A2): `HttpOnly` always,
/// `SameSite=Lax`, `Path=/`, `Secure` only when the public URL is
/// `https` (config-driven, never hardcoded).
const COOKIE_PATH_ATTRIBUTE: &str = "Path=/";
const COOKIE_HTTP_ONLY_ATTRIBUTE: &str = "HttpOnly";
const COOKIE_SAME_SITE_ATTRIBUTE: &str = "SameSite=Lax";
const COOKIE_SECURE_ATTRIBUTE: &str = "Secure";

/// The `Bearer ` scheme prefix for `Authorization` headers. Shared
/// with `routes::tus`, which also accepts minted upload JWTs.
pub(crate) const BEARER_SCHEME_PREFIX: &str = "Bearer ";

/// Header the API key is sent in (FR-E3: a header, never the URL).
const API_KEY_HEADER_NAME: &str = "x-api-key";

/// Build the auth router. The `state` argument is required by the
/// merge convention (`Router<AppState>`); handlers read state through
/// the `State` extractor, so the value itself is not used here.
/// Legacy mount: mounted under `/v1` only, paths unchanged.
pub fn routes(state: AppState) -> Router<AppState> {
    let _ = state;
    Router::new()
        .route("/auth/register", post(register))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/auth/change-password", post(change_password))
        .route("/users/me", get(get_me).patch(update_me))
        .route("/users/me/quota", get(get_quota))
        .route("/tokens/upload", post(mint_upload_token))
        .route("/api-keys", post(create_api_key).get(list_api_keys))
        .route("/api-keys/{id}", delete(revoke_api_key))
}

/// Build the `/api/v1` auth router (Batch 1.5 renames): the auth
/// flows keep their paths, the profile moves from `/users/me` to
/// `/me` (typed: locale/theme, no opaque `settings` blob — Phase 1,
/// item 1.2), `GET /auth/session` is new, and the typed settings +
/// storage-usage endpoints live here (Phase 1, items 1.2–1.3).
/// `/users/me/quota` is NOT mounted here: it is replaced by
/// `GET /storage/usage` (item 1.3) and the old path 404s under
/// `/api/v1`; the legacy `/v1/users/me/quota` keeps working.
pub fn routes_api_v1(state: AppState) -> Router<AppState> {
    let _ = state;
    Router::new()
        .route("/auth/register", post(register))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/auth/change-password", post(change_password))
        .route("/auth/session", get(session))
        .route("/me", get(get_me_api_v1).patch(update_me_api_v1))
        .route(
            "/settings",
            get(get_settings_api_v1).patch(patch_settings_api_v1),
        )
        .route(
            "/settings/compression",
            get(get_compression_settings_api_v1).put(put_compression_settings_api_v1),
        )
        .route("/storage/usage", get(get_storage_usage_api_v1))
        .route("/tokens/upload", post(mint_upload_token))
        .route("/api-keys", post(create_api_key).get(list_api_keys))
        .route("/api-keys/{id}", delete(revoke_api_key))
}

/// Auth middleware for the other streams (see the module docs).
/// Mount with `middleware::from_fn_with_state(state, auth_middleware)`
/// on the API router. A valid credential inserts `CurrentUser`; anything
/// else inserts nothing and the request continues unmodified.
pub async fn auth_middleware(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let headers = request.headers().clone();
    if let Ok(context) = authenticate(&state, &headers).await {
        request.extensions_mut().insert(CurrentUser {
            id: context.user_id,
            is_admin: context.is_admin,
            method: context.method,
        });
    }
    next.run(request).await
}

// ---------------------------------------------------------------------------
// Request / response DTOs (wire shapes only; validation is the service's)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RegisterRequest {
    email: String,
    password: String,
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LoginRequest {
    email: String,
    password: String,
}

#[derive(Debug, Deserialize)]
struct ChangePasswordRequest {
    current_password: String,
    new_password: String,
}

#[derive(Debug, Deserialize)]
struct UpdateProfileRequest {
    display_name: Option<String>,
    compression_preset: Option<String>,
    settings: Option<Value>,
    /// Flat settings fields (merged into `settings` before the service
    /// call, so the frontend can send them top-level instead of nested
    /// under `settings`).
    jpeg_quality: Option<u8>,
    png_level: Option<u8>,
    strip_metadata: Option<bool>,
    keep_original: Option<bool>,
    language: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MintUploadTokenRequest {
    folder_id: String,
    operations: Option<Vec<String>>,
    lifetime_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct CreateApiKeyRequest {
    name: Option<String>,
    scopes: Vec<String>,
    root_folder_id: Option<String>,
    origins: Option<Vec<String>>,
}

/// The login / registration response: the profile, the API JWT for API
/// clients, and the session cookie (set as a header, not in the body).
#[derive(Debug, Serialize)]
struct AuthResponse {
    user: open_drive_core::services::auth_service::UserProfile,
    access_token: String,
    token_type: &'static str,
    expires_in_secs: u64,
}

// ---------------------------------------------------------------------------
// Header / cookie helpers
// ---------------------------------------------------------------------------

/// Build an [`AuthService`] from shared state. The rate limiter is the
/// single shared instance in `AppState`, so budgets survive across
/// requests (a fresh limiter per request would never limit anything).
fn service(state: &AppState) -> AuthService {
    AuthService::new(
        state.db.clone(),
        state.config.clone(),
        state.auth_rate_limiter.clone(),
    )
}

/// The client IP for rate limiting and audit (`actor_ip`, FR-L3):
/// first `X-Forwarded-For` entry (the deployment sits behind Caddy,
/// FR-O2), else `X-Real-IP`, else `unknown`. Never a secret.
fn client_ip(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|forwarded| forwarded.split(',').next())
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            headers
                .get("x-real-ip")
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|ip| !ip.is_empty())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// The `User-Agent` header, if present (audit `user_agent`, FR-L3).
fn user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(ToString::to_string)
}

/// Whether the session cookie must carry the `Secure` attribute: only
/// when the configured public URL uses `https` (the literal below is
/// the URL-scheme check, the same pattern foundation `db.rs` uses for
/// the `sqlite://` scheme — not an environment value). Shared with
/// the CSRF cookie builder in `routes::csrf`.
pub(crate) fn cookie_secure(state: &AppState) -> bool {
    state.config.public_url.starts_with("https://")
}

/// The raw session token from the `Cookie` header, if present.
fn session_token_from_headers(headers: &HeaderMap) -> Option<String> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some(token) = part.strip_prefix(&format!("{SESSION_COOKIE_NAME}="))
            && !token.is_empty()
        {
            return Some(token.to_string());
        }
    }
    None
}

/// The Bearer token from `Authorization`, if present.
fn bearer_token_from_headers(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix(BEARER_SCHEME_PREFIX)
        .filter(|token| !token.is_empty())
        .map(ToString::to_string)
}

/// The API key from the `X-API-Key` header, if present (FR-E3).
fn api_key_from_headers(headers: &HeaderMap) -> Option<String> {
    headers
        .get(API_KEY_HEADER_NAME)
        .and_then(|value| value.to_str().ok())
        .filter(|key| !key.is_empty())
        .map(ToString::to_string)
}

/// A `Set-Cookie` value that installs the session cookie.
fn set_session_cookie(state: &AppState, token: &str, max_age_secs: u64) -> AppResult<HeaderValue> {
    let mut cookie = format!(
        "{SESSION_COOKIE_NAME}={token}; {COOKIE_PATH_ATTRIBUTE}; \
         {COOKIE_HTTP_ONLY_ATTRIBUTE}; {COOKIE_SAME_SITE_ATTRIBUTE}; Max-Age={max_age_secs}"
    );
    if cookie_secure(state) {
        cookie.push_str(&format!("; {COOKIE_SECURE_ATTRIBUTE}"));
    }
    HeaderValue::from_str(&cookie).map_err(|_| AppError::Internal)
}

/// A `Set-Cookie` value that clears the session cookie.
fn clear_session_cookie(state: &AppState) -> AppResult<HeaderValue> {
    let mut cookie = format!(
        "{SESSION_COOKIE_NAME}=; {COOKIE_PATH_ATTRIBUTE}; \
         {COOKIE_HTTP_ONLY_ATTRIBUTE}; {COOKIE_SAME_SITE_ATTRIBUTE}; Max-Age=0"
    );
    if cookie_secure(state) {
        cookie.push_str(&format!("; {COOKIE_SECURE_ATTRIBUTE}"));
    }
    HeaderValue::from_str(&cookie).map_err(|_| AppError::Internal)
}

/// Attach a `Set-Cookie` header to a response header map. Appends
/// (never inserts): login/register set two cookies (session + CSRF)
/// and logout clears both, so a second value must not replace the
/// first.
fn with_cookie(headers: &mut HeaderMap, cookie: HeaderValue) {
    headers.append(header::SET_COOKIE, cookie);
}

/// Resolve the caller from the request headers (cookie, then Bearer,
/// then API key — see `AuthService::authenticate`).
async fn authenticate(state: &AppState, headers: &HeaderMap) -> AppResult<AuthContext> {
    service(state)
        .authenticate(
            session_token_from_headers(headers).as_deref(),
            bearer_token_from_headers(headers).as_deref(),
            api_key_from_headers(headers).as_deref(),
        )
        .await
}

/// Resolve the caller and require a credential that may manage the
/// account (session or API JWT — an API key may not manage keys, change
/// the password, or edit the profile).
async fn authenticate_account(state: &AppState, headers: &HeaderMap) -> AppResult<AuthContext> {
    let context = authenticate(state, headers).await?;
    match context.method {
        AuthMethod::Session | AuthMethod::ApiJwt => Ok(context),
        AuthMethod::ApiKey => Err(AppError::Forbidden),
    }
}

/// The current session id, when the caller authenticated by cookie.
/// Needed by logout (revoke this session) and password change (keep
/// this session, revoke the others).
async fn current_session_id(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let raw = session_token_from_headers(headers)?;
    service(state)
        .authenticate_session(&raw)
        .await
        .ok()
        .map(|(_user_id, session_id)| session_id)
}

/// A JSON body for an auth response, with the session cookie and the
/// CSRF cookie attached (Phase 1, item 1.9: the double-submit token
/// is minted at login/registration, so the browser holds it before
/// its first mutation).
fn auth_response(
    state: &AppState,
    status: StatusCode,
    user: open_drive_core::services::auth_service::UserProfile,
    session_token: &str,
    api_jwt: String,
) -> AppResult<(StatusCode, HeaderMap, Json<Value>)> {
    let mut headers = HeaderMap::new();
    with_cookie(
        &mut headers,
        set_session_cookie(state, session_token, state.config.session_expiry_secs)?,
    );
    with_cookie(
        &mut headers,
        crate::routes::csrf::set_csrf_cookie(state, &crate::routes::csrf::generate_csrf_token())?,
    );
    let body = AuthResponse {
        user,
        access_token: api_jwt,
        token_type: "Bearer",
        expires_in_secs: state.config.api_jwt_lifetime_secs,
    };
    let value = serde_json::to_value(body)?;
    Ok((status, headers, Json(value)))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `POST /v1/auth/register` (FR-A1). 201 + session cookie + API JWT.
/// Rate-limited per client IP (see the service).
async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RegisterRequest>,
) -> Result<(StatusCode, HeaderMap, Json<Value>), AppError> {
    let (user, session, api_jwt) = service(&state)
        .register(
            &body.email,
            &body.password,
            body.display_name.as_deref(),
            Some(&client_ip(&headers)),
            user_agent(&headers).as_deref(),
        )
        .await?;
    auth_response(&state, StatusCode::CREATED, user, &session.token, api_jwt)
}

/// `POST /v1/auth/login` (FR-A1, FR-A4). 200 + session cookie + API JWT.
/// A wrong password and an unknown email both return 401 with the same
/// code; failures are rate-limited and logged by the service.
async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> Result<(StatusCode, HeaderMap, Json<Value>), AppError> {
    let (user, session, api_jwt) = service(&state)
        .login(
            &body.email,
            &body.password,
            Some(&client_ip(&headers)),
            user_agent(&headers).as_deref(),
        )
        .await?;
    auth_response(&state, StatusCode::OK, user, &session.token, api_jwt)
}

/// `POST /v1/auth/logout` (FR-A3). Revokes the session server-side and
/// clears the cookie. Requires the session cookie; a Bearer-only caller
/// has no revocable session to log out of, so it gets a 401.
async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<(StatusCode, HeaderMap), AppError> {
    let session_id = current_session_id(&state, &headers)
        .await
        .ok_or(AppError::Unauthorized)?;
    service(&state)
        .logout(
            &session_id,
            Some(&client_ip(&headers)),
            user_agent(&headers).as_deref(),
        )
        .await?;
    let mut response_headers = HeaderMap::new();
    with_cookie(&mut response_headers, clear_session_cookie(&state)?);
    with_cookie(
        &mut response_headers,
        crate::routes::csrf::clear_csrf_cookie(&state)?,
    );
    Ok((StatusCode::NO_CONTENT, response_headers))
}

/// `POST /v1/auth/change-password` (FR-A3). Session or API JWT only —
/// an API key may not change the account password.
async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordRequest>,
) -> Result<Json<Value>, AppError> {
    let context = authenticate_account(&state, &headers).await?;
    let session_id = current_session_id(&state, &headers).await;
    let user = service(&state)
        .change_password(
            &context.user_id,
            &body.current_password,
            &body.new_password,
            session_id.as_deref(),
            Some(&client_ip(&headers)),
            user_agent(&headers).as_deref(),
        )
        .await?;
    Ok(Json(json!({ "user": user })))
}

/// `GET /api/v1/auth/session` — session introspection (doc 12 §2.2
/// #1). Returns the current caller summary: the profile (same DTO as
/// `GET /me`), how the caller authenticated (`session` / `api_jwt` /
/// `api_key`), and whether they are an admin. Any credential the auth
/// layer accepts counts; with no (or an invalid) credential the answer
/// is 401. No avatar field: no avatar data exists anywhere in the user
/// model, so none is invented. No session expiry is reported: API-JWT
/// and API-key callers have no session to expire.
async fn session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let context = authenticate(&state, &headers).await?;
    let user = service(&state).get_profile(&context.user_id).await?;
    Ok(Json(json!({
        "user": user,
        "method": context.method.as_str(),
        "is_admin": context.is_admin,
    })))
}

/// `GET /v1/users/me` / `GET /api/v1/me`.
async fn get_me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let context = authenticate(&state, &headers).await?;
    let user = service(&state).get_profile(&context.user_id).await?;
    Ok(Json(json!({ "user": user })))
}

/// `PATCH /v1/users/me` / `PATCH /api/v1/me` (FR-C1 settings surface). Session or API JWT.
/// Flat settings fields (`jpeg_quality`, `png_level`,
/// `strip_metadata`, `keep_original`, `language`) are merged into the
/// `settings` object before the service call; an explicit `settings`
/// object wins on a key collision.
async fn update_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<UpdateProfileRequest>,
) -> Result<Json<Value>, AppError> {
    let context = authenticate_account(&state, &headers).await?;
    let mut settings = body.settings.unwrap_or(Value::Object(Default::default()));
    if let Value::Object(map) = &mut settings {
        if let Some(value) = body.jpeg_quality {
            map.entry("jpeg_quality".to_string())
                .or_insert_with(|| json!(value));
        }
        if let Some(value) = body.png_level {
            map.entry("png_level".to_string())
                .or_insert_with(|| json!(value));
        }
        if let Some(value) = body.strip_metadata {
            map.entry("strip_metadata".to_string())
                .or_insert_with(|| json!(value));
        }
        if let Some(value) = body.keep_original {
            map.entry("keep_original".to_string())
                .or_insert_with(|| json!(value));
        }
        if let Some(value) = body.language {
            map.entry("language".to_string())
                .or_insert_with(|| json!(value));
        }
    }
    let settings = if settings.is_null() {
        None
    } else {
        Some(settings)
    };
    let user = service(&state)
        .update_profile(
            &context.user_id,
            &UpdateProfilePatch {
                display_name: body.display_name,
                compression_preset: body.compression_preset,
                settings,
            },
        )
        .await?;
    Ok(Json(json!({ "user": user })))
}

/// `GET /v1/users/me/quota` (FR-V4).
async fn get_quota(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let context = authenticate(&state, &headers).await?;
    let quota = service(&state).quota(&context.user_id).await?;
    Ok(Json(json!({ "quota": quota })))
}

// ---------------------------------------------------------------------------
// Typed settings + storage usage (Phase 1, items 1.2–1.3, `/api/v1` only)
// ---------------------------------------------------------------------------

/// Reject the removed `keep_original` setting on a typed endpoint
/// (Phase 1, item 1.15): the setting is no longer accepted or stored
/// by any `/api/v1` endpoint — the original is always kept, so the
/// toggle carried no behaviour. A 422 names the field in
/// `error.details.detail` (the envelope's field-detail slot).
fn reject_keep_original(body: &Value) -> AppResult<()> {
    if body.get("keep_original").is_some() {
        return Err(AppError::validation_failed(
            "settings.keep_original_removed",
        ));
    }
    Ok(())
}

/// Read an optional string field from a typed-settings body. A present
/// non-string value is a 422 naming the field (`invalid_key`), never a
/// bare 400: the `/api/v1` contract is 422-with-field-details for every
/// bad settings value. Explicit `null` counts as absent (PATCH
/// semantics: leave the stored value alone).
fn optional_string(
    body: &Value,
    key: &str,
    invalid_key: &'static str,
) -> AppResult<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(AppError::validation_failed(invalid_key)),
    }
}

/// Read an optional unsigned field from a typed-compression body, with
/// the same 422-with-field-details rule as [`optional_string`].
fn optional_u64(body: &Value, key: &str, invalid_key: &'static str) -> AppResult<Option<u64>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| AppError::validation_failed(invalid_key)),
        Some(_) => Err(AppError::validation_failed(invalid_key)),
    }
}

/// Read an optional boolean field from a typed-compression body.
fn optional_bool(body: &Value, key: &str, invalid_key: &'static str) -> AppResult<Option<bool>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(AppError::validation_failed(invalid_key)),
    }
}

/// `GET /api/v1/me` — the typed profile: locale/theme as typed fields,
/// no opaque `settings` blob (Phase 1, item 1.2). The legacy
/// `GET /v1/users/me` keeps returning the blob, byte-identical.
async fn get_me_api_v1(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let context = authenticate(&state, &headers).await?;
    let user = service(&state).get_typed_profile(&context.user_id).await?;
    Ok(Json(json!({ "user": user })))
}

/// `PATCH /api/v1/me` — the typed profile update: display name,
/// locale, theme, compression preset. Session or API JWT only (same
/// rule as the legacy `PATCH /v1/users/me`). `keep_original` is
/// rejected (item 1.15); an opaque `settings` object is not accepted
/// here — typed fields are the only transport under `/api/v1`.
async fn update_me_api_v1(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let context = authenticate_account(&state, &headers).await?;
    reject_keep_original(&body)?;
    let display_name = optional_string(&body, "display_name", "auth.invalid_display_name")?;
    let locale = optional_string(&body, "locale", "settings.invalid_locale")?;
    let theme = optional_string(&body, "theme", "settings.invalid_theme")?;
    let compression_preset = optional_string(
        &body,
        "compression_preset",
        "settings.invalid_compression_preset",
    )?;
    let user = service(&state)
        .update_typed_profile(
            &context.user_id,
            display_name,
            locale,
            theme,
            compression_preset,
        )
        .await?;
    Ok(Json(json!({ "user": user })))
}

/// `GET /api/v1/settings` — typed account settings (locale, theme,
/// compression preset), stored server-side per user (decision D-05).
async fn get_settings_api_v1(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let context = authenticate(&state, &headers).await?;
    let settings = service(&state).get_settings(&context.user_id).await?;
    Ok(Json(json!({ "settings": settings })))
}

/// `PATCH /api/v1/settings` — partial typed settings update. Session
/// or API JWT only. Invalid values are 422 with a field detail
/// (`settings.invalid_locale`, `settings.invalid_theme`,
/// `settings.invalid_compression_preset`); `keep_original` is rejected
/// (item 1.15). Unknown keys are ignored (forward compatibility, the
/// same rule as the legacy profile patch).
async fn patch_settings_api_v1(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let context = authenticate_account(&state, &headers).await?;
    reject_keep_original(&body)?;
    let locale = optional_string(&body, "locale", "settings.invalid_locale")?;
    let theme = optional_string(&body, "theme", "settings.invalid_theme")?;
    let compression_preset = optional_string(
        &body,
        "compression_preset",
        "settings.invalid_compression_preset",
    )?;
    let settings = service(&state)
        .update_settings(&context.user_id, locale, theme, compression_preset)
        .await?;
    Ok(Json(json!({ "settings": settings })))
}

/// `GET /api/v1/settings/compression` — typed compression settings:
/// the effective preset + per-format values. Compression applies to
/// future uploads only (`future_uploads_only: true`, decision D-11).
async fn get_compression_settings_api_v1(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let context = authenticate(&state, &headers).await?;
    let settings = service(&state)
        .get_compression_settings(&context.user_id)
        .await?;
    Ok(Json(json!({ "compression": settings })))
}

/// `PUT /api/v1/settings/compression` — typed compression update.
/// Session or API JWT only. Any subset may be sent; omitted fields
/// keep their stored value and the full resolved settings are
/// returned. Invalid values are 422 with a field detail
/// (`settings.invalid_jpeg_quality`, `settings.invalid_png_level`,
/// `settings.invalid_strip_metadata`,
/// `settings.invalid_compression_preset`); `keep_original` is rejected
/// (item 1.15).
async fn put_compression_settings_api_v1(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let context = authenticate_account(&state, &headers).await?;
    reject_keep_original(&body)?;
    let preset = optional_string(&body, "preset", "settings.invalid_compression_preset")?;
    let jpeg_quality = optional_u64(&body, "jpeg_quality", "settings.invalid_jpeg_quality")?
        .map(u8::try_from)
        .transpose()
        .map_err(|_| AppError::validation_failed("settings.invalid_jpeg_quality"))?;
    let png_level = optional_u64(&body, "png_level", "settings.invalid_png_level")?
        .map(u8::try_from)
        .transpose()
        .map_err(|_| AppError::validation_failed("settings.invalid_png_level"))?;
    let strip_metadata = optional_bool(&body, "strip_metadata", "settings.invalid_strip_metadata")?;
    let settings = service(&state)
        .update_compression_settings(
            &context.user_id,
            preset,
            jpeg_quality,
            png_level,
            strip_metadata,
        )
        .await?;
    Ok(Json(json!({ "compression": settings })))
}

/// `GET /api/v1/storage/usage` — used-only storage usage (Phase 1,
/// item 1.3): live aggregates, no quota, no total, no plan. Replaces
/// `GET /api/v1/users/me/quota`, which no longer exists.
async fn get_storage_usage_api_v1(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let context = authenticate(&state, &headers).await?;
    let usage = service(&state).storage_usage(&context.user_id).await?;
    Ok(Json(json!({ "storage": usage })))
}

/// `POST /v1/tokens/upload` (FR-E4, AC25). API-key authentication ONLY:
/// a session or a Bearer JWT cannot mint an upload token, and the
/// minted JWT — never the API key — is what the browser receives.
async fn mint_upload_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<MintUploadTokenRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let raw_key = api_key_from_headers(&headers).ok_or(AppError::Unauthorized)?;
    let key = service(&state).verify_api_key(&raw_key).await?;
    let token = service(&state)
        .mint_upload_token(&key, &body.folder_id, body.operations, body.lifetime_secs)
        .await?;
    Ok((
        StatusCode::OK,
        Json(json!({
            "token": token.token,
            "token_type": "Bearer",
            "expires_at": token.expires_at,
            "expires_in_secs": token.expires_in_secs,
            "folder_id": token.folder_id,
            "operations": token.operations,
        })),
    ))
}

/// `POST /v1/api-keys` (FR-E3). 201; the response is the only one that
/// ever carries the raw key.
async fn create_api_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateApiKeyRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let context = authenticate_account(&state, &headers).await?;
    let created: ApiKeyCreated = service(&state)
        .create_api_key(CreateApiKeyParams {
            owner_id: &context.user_id,
            name: body.name.as_deref(),
            scopes: &body.scopes,
            root_folder_id: body.root_folder_id.as_deref(),
            origins: &body.origins.unwrap_or_default(),
            actor_ip: Some(&client_ip(&headers)),
            user_agent: user_agent(&headers).as_deref(),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(json!({ "api_key": created }))))
}

/// `GET /v1/api-keys` (FR-E3). Cursor-paginated; never reveals a key.
/// `sort` must be `created_at` (the only key) when given; `order` is
/// `asc` / `desc` (default).
#[derive(Debug, Deserialize)]
pub struct ListApiKeysQuery {
    pub sort: Option<String>,
    pub order: Option<String>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

async fn list_api_keys(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListApiKeysQuery>,
) -> Result<Json<Value>, AppError> {
    if let Some(sort) = query.sort.as_deref()
        && sort != "created_at"
    {
        return Err(AppError::validation_failed("list.invalid_sort"));
    }
    let order = match query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let params = PageParams {
        page_size: query.page_size,
        page_token: query.page_token,
    };
    let context = authenticate_account(&state, &headers).await?;
    let page = service(&state)
        .list_api_keys(&context.user_id, &params, order)
        .await?;
    Ok(Json(json!({
        "items": page.items,
        "next_page_token": page.next_page_token,
    })))
}

/// `DELETE /v1/api-keys/{id}` (FR-E3). Soft-revokes the key; 204.
async fn revoke_api_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
) -> Result<StatusCode, AppError> {
    let context = authenticate_account(&state, &headers).await?;
    service(&state)
        .revoke_api_key(
            &context.user_id,
            &key_id,
            Some(&client_ip(&headers)),
            user_agent(&headers).as_deref(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
