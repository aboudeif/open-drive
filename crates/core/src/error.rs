//! Machine-readable API errors (doc 02 FR-E2, NFR-S6).
//!
//! Every error the API returns is an [`AppError`]: a stable machine-readable
//! `code`, an HTTP status, and a `message` that is a stable key — never
//! internal details, never a secret, never a file path or a database error.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// Error codes returned to API clients. The code is the contract; the
/// human-readable text lives in the frontend locale files (NFR-C2).
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// The requested resource does not exist (404).
    #[error("not_found")]
    NotFound,

    /// A 404 with a specific stable code (e.g. `user.not_found` for
    /// the email lookup): the client must distinguish *which* lookup
    /// missed, and plain [`Self::NotFound`] only ever says
    /// `not_found`.
    #[error("{detail}")]
    NotFoundDetail { detail: &'static str },

    /// Authentication is missing or invalid (401).
    #[error("unauthorized")]
    Unauthorized,

    /// The authenticated caller may not perform this action (403).
    #[error("forbidden")]
    Forbidden,

    /// Optimistic-concurrency conflict or version/offset mismatch (409).
    #[error("conflict")]
    Conflict,

    /// Input failed validation. The payload is a stable detail key
    /// (e.g. `config.invalid_value`), never the offending value.
    #[error("validation_failed")]
    ValidationFailed { detail: &'static str },

    /// The declared or actual payload exceeds a configured limit (413).
    #[error("payload_too_large")]
    PayloadTooLarge,

    /// An upload would take the effective owner past their storage
    /// quota (FL-57: code `storage.quota_exceeded`, 413). Distinct
    /// from [`Self::PayloadTooLarge`] so the UI can say "storage full"
    /// instead of "file too large".
    #[error("storage.quota_exceeded")]
    QuotaExceeded,

    /// A tus chunk offset does not match the server's offset (409).
    #[error("offset_mismatch")]
    OffsetMismatch,

    /// A rate limit was hit (429).
    #[error("rate_limited")]
    RateLimited,

    /// A cookie-authenticated state-changing request arrived without
    /// a valid CSRF token (403, Phase 1 item 1.9). The code is stable;
    /// no detail is leaked (a token mismatch and a missing token are
    /// indistinguishable to the caller).
    #[error("csrf_failed")]
    CsrfFailed,

    /// An unexpected internal failure (500). The cause is logged
    /// server-side with `tracing`; the client only sees the code.
    #[error("internal")]
    Internal,

    /// A dependency is temporarily unavailable (503).
    #[error("unavailable")]
    Unavailable,
}

impl AppError {
    /// Construct a validation error carrying a stable detail key.
    pub fn validation_failed(detail: &'static str) -> Self {
        Self::ValidationFailed { detail }
    }

    /// Construct a 404 carrying a specific stable code.
    pub fn not_found_detail(detail: &'static str) -> Self {
        Self::NotFoundDetail { detail }
    }

    /// The stable machine-readable code for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NotFoundDetail { detail } => detail,
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::Conflict => "conflict",
            Self::ValidationFailed { .. } => "validation_failed",
            Self::PayloadTooLarge => "payload_too_large",
            Self::QuotaExceeded => "storage.quota_exceeded",
            Self::OffsetMismatch => "offset_mismatch",
            Self::RateLimited => "rate_limited",
            Self::CsrfFailed => "csrf_failed",
            Self::Internal => "internal",
            Self::Unavailable => "unavailable",
        }
    }

    /// The HTTP status for this error.
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::NotFoundDetail { .. } => StatusCode::NOT_FOUND,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::Conflict => StatusCode::CONFLICT,
            Self::ValidationFailed { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            Self::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::QuotaExceeded => StatusCode::PAYLOAD_TOO_LARGE,
            Self::OffsetMismatch => StatusCode::CONFLICT,
            Self::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::CsrfFailed => StatusCode::FORBIDDEN,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    /// The message key sent to the client. This is a stable key, never
    /// internal detail: the UI maps it to localised text.
    pub fn message_key(&self) -> &'static str {
        match self {
            Self::ValidationFailed { detail } => detail,
            other => other.code(),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let body = Json(json!({
            "code": self.code(),
            "message": self.message_key(),
        }));
        (status, body).into_response()
    }
}

impl From<sqlx::migrate::MigrateError> for AppError {
    fn from(err: sqlx::migrate::MigrateError) -> Self {
        tracing::error!(error = %err, "database migration error");
        Self::Internal
    }
}

impl From<sqlx::Error> for AppError {
    fn from(err: sqlx::Error) -> Self {
        tracing::error!(error = %err, "database error");
        Self::Internal
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        tracing::error!(error = %err, "io error");
        Self::Internal
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        tracing::error!(error = %err, "json error");
        Self::Internal
    }
}

impl From<argon2::password_hash::Error> for AppError {
    fn from(err: argon2::password_hash::Error) -> Self {
        // Never log the hash itself; the error type carries no secret.
        tracing::error!(error = %err, "password hash error");
        Self::Internal
    }
}

impl From<tokio::task::JoinError> for AppError {
    fn from(err: tokio::task::JoinError) -> Self {
        tracing::error!(error = %err, "background task join error");
        Self::Internal
    }
}

/// Convenience alias used across the core crate.
pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_map_to_the_documented_statuses() {
        assert_eq!(AppError::NotFound.status_code(), StatusCode::NOT_FOUND);
        assert_eq!(
            AppError::Unauthorized.status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(AppError::Forbidden.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(AppError::Conflict.status_code(), StatusCode::CONFLICT);
        assert_eq!(
            AppError::PayloadTooLarge.status_code(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(AppError::QuotaExceeded.code(), "storage.quota_exceeded");
        assert_eq!(
            AppError::QuotaExceeded.status_code(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(AppError::OffsetMismatch.status_code(), StatusCode::CONFLICT);
        assert_eq!(
            AppError::RateLimited.status_code(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(AppError::CsrfFailed.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(AppError::CsrfFailed.code(), "csrf_failed");
        assert_eq!(
            AppError::Internal.status_code(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            AppError::Unavailable.status_code(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            AppError::validation_failed("test.key").status_code(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        // A detailed 404 keeps its own code and stays a 404.
        let lookup = AppError::not_found_detail("user.not_found");
        assert_eq!(lookup.code(), "user.not_found");
        assert_eq!(lookup.message_key(), "user.not_found");
        assert_eq!(lookup.status_code(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn message_is_a_key_never_internal_detail() {
        assert_eq!(AppError::Internal.message_key(), "internal");
        assert_eq!(
            AppError::validation_failed("config.invalid_value").message_key(),
            "config.invalid_value"
        );
        assert_eq!(AppError::NotFound.code(), "not_found");
        assert_eq!(AppError::OffsetMismatch.code(), "offset_mismatch");
    }
}
