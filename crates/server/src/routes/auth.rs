//! Authenticated-caller extraction for Stream 5 routes.
//!
//! Contract with Stream 2 (auth): Stream 2's auth middleware verifies
//! the session cookie / Bearer JWT / API key and inserts a
//! [`CurrentUser`] into request extensions. These routes only read that
//! extension — they never parse credentials themselves. If the extension
//! is absent the request is unauthenticated (`401`).
//!
//! Integration tests supply the extension directly from a test-only
//! middleware (see `crates/server/tests/common.rs`); production never
//! uses that path.

use axum::extract::FromRequestParts;
use axum::extract::OptionalFromRequestParts;
use axum::http::HeaderMap;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use open_drive_core::error::AppError;
use open_drive_core::services::auth_service::AuthMethod;
use open_drive_core::services::{Actor, RequestMeta};
use open_drive_core::types::Id;

/// The authenticated caller, as established by Stream 2's auth layer.
#[derive(Debug, Clone)]
pub struct CurrentUser {
    /// The caller's user id.
    pub id: String,
    /// Whether the caller is an admin.
    pub is_admin: bool,
    /// How the caller authenticated (Phase 1, item 1.9): the CSRF
    /// middleware only challenges cookie (`Session`) callers — a
    /// Bearer JWT or API key is an explicit, non-ambient credential
    /// and is never CSRF-checked.
    pub method: AuthMethod,
}

impl CurrentUser {
    /// Convert into the service-layer [`Actor`].
    pub fn as_actor(&self) -> Actor {
        Actor::new(&self.id, self.is_admin)
    }
}

impl<S> FromRequestParts<S> for CurrentUser
where
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<CurrentUser>()
            .cloned()
            .ok_or(AppError::Unauthorized)
    }
}

/// The optional form of [`CurrentUser`]: axum 0.8's `Option<T>`
/// extractor requires `T: OptionalFromRequestParts`, and a plain
/// `FromRequestParts` impl is not enough. A missing extension is
/// `Ok(None)` — never an error — so the tus routes can fall back to
/// the upload-JWT caller resolution; a present extension is `Some`.
/// This is the same read as `FromRequestParts` above, only optional.
impl<S> OptionalFromRequestParts<S> for CurrentUser
where
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(parts.extensions.get::<CurrentUser>().cloned())
    }
}

/// Build [`RequestMeta`] for an audit event from request headers:
/// source IP from `X-Forwarded-For` (first entry, as set by the reverse
/// proxy — FR-O2), user agent from `User-Agent`, correlation id from
/// `X-Request-Id` when the client supplies one, otherwise generated
/// server-side. No header value is ever trusted as an identity.
pub fn request_meta(headers: &HeaderMap) -> RequestMeta {
    let actor_ip = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let user_agent = headers
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let correlation_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .filter(|value| !value.is_empty())
        .or_else(|| Some(Id::new().to_string()));
    RequestMeta::new(actor_ip, user_agent, correlation_id)
}

/// Test-only auth middleware: reads `x-test-user-id` (+ `x-test-admin:
/// true`) and inserts a [`CurrentUser`]. Used ONLY by the integration
/// tests in `crates/server/tests/`; it is never mounted in production
/// routing. (Kept here so the tests and the routes share the exact
/// extension type.)
///
/// The simulated auth method comes from `x-test-auth-method`
/// (`session` / `api_jwt` / `api_key`) and defaults to `api_jwt`: the
/// header simulates an explicit Bearer caller, never an ambient
/// cookie, so existing mutation tests (which model API clients) are
/// not CSRF-challenged. CSRF tests opt into `session` explicitly.
pub async fn test_auth_middleware(
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if let Some(user_id) = request
        .headers()
        .get("x-test-user-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
    {
        let is_admin = request
            .headers()
            .get("x-test-admin")
            .and_then(|value| value.to_str().ok())
            == Some("true");
        let method = match request
            .headers()
            .get("x-test-auth-method")
            .and_then(|value| value.to_str().ok())
        {
            Some("session") => AuthMethod::Session,
            Some("api_key") => AuthMethod::ApiKey,
            _ => AuthMethod::ApiJwt,
        };
        request.extensions_mut().insert(CurrentUser {
            id: user_id,
            is_admin,
            method,
        });
    }
    next.run(request).await
}

/// Render an [`AppError`] as the standard error body (used by the
/// export handler, which returns a raw [`Response`]).
pub fn error_response(err: AppError) -> Response {
    let status = err.status_code();
    let body = serde_json::json!({
        "code": err.code(),
        "message": err.message_key(),
    });
    (status, axum::Json(body)).into_response()
}
