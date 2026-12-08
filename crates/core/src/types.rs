//! Shared DTOs and pagination primitives used by the API and services.
//!
//! Kept minimal on purpose: each later stream adds the DTOs its own
//! endpoints need. The one thing that must be shared from day one is
//! cursor pagination (FR-F8), because every list endpoint uses it.

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::config::{PAGE_SIZE_DEFAULT, PAGE_SIZE_MAX};
use crate::error::{AppError, AppResult};

/// A newtype for database row IDs. IDs are UUID v4 strings (TEXT in
/// SQLite); generating them here keeps ID creation in exactly one place.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id(pub String);

impl Id {
    /// Generate a fresh random ID.
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }

    /// Wrap an existing ID string (e.g. read back from the database).
    pub fn from_string(value: String) -> Self {
        Self(value)
    }

    /// The inner string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for Id {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Client-supplied pagination parameters for a list endpoint.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PageParams {
    /// Requested page size; defaults and clamps per FR-F8.
    pub page_size: Option<u32>,
    /// Opaque cursor from a previous response's `next_page_token`.
    pub page_token: Option<String>,
}

impl PageParams {
    /// Resolve the effective page size: default when absent, clamped to
    /// the documented maximum (values above the max are coerced, FR-F8).
    pub fn page_size(&self) -> u32 {
        self.page_size
            .unwrap_or(PAGE_SIZE_DEFAULT)
            .clamp(1, PAGE_SIZE_MAX)
    }

    /// Decode the opaque cursor, if one was supplied.
    pub fn cursor(&self) -> AppResult<Option<Cursor>> {
        match &self.page_token {
            Some(token) => Ok(Some(Cursor::decode(token)?)),
            None => Ok(None),
        }
    }
}

/// A page of results with an opaque cursor for the next page.
/// `next_page_token` is `None` when the end of the list is reached.
#[derive(Debug, Clone, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_page_token: Option<String>,
}

/// An opaque pagination cursor: the sort key of the last item returned
/// (`(created_at_ms, id)`), encoded so clients cannot forge it.
/// Ordering is by `created_at_ms` descending, then `id` descending — the
/// same order every cursor-paginated query must use, so a concurrent
/// mutation neither duplicates nor drops entries (FR-F8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub created_at_ms: i64,
    pub id: String,
}

impl Cursor {
    /// Encode a cursor for the wire (URL-safe base64, no padding).
    pub fn encode(&self) -> String {
        let raw = serde_json::json!({
            "t": self.created_at_ms,
            "id": self.id,
        });
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.to_string())
    }

    /// Decode a client-supplied cursor. A malformed token is a validation
    /// error, and the caller restarts pagination from the first page
    /// (the `reset` semantics of FR-E2).
    pub fn decode(token: &str) -> AppResult<Self> {
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|_| AppError::validation_failed("pagination.invalid_token"))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| AppError::validation_failed("pagination.invalid_token"))?;
        let created_at_ms = value
            .get("t")
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| AppError::validation_failed("pagination.invalid_token"))?;
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| AppError::validation_failed("pagination.invalid_token"))?
            .to_string();
        Ok(Self { created_at_ms, id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_size_defaults_and_clamps() {
        assert_eq!(PageParams::default().page_size(), PAGE_SIZE_DEFAULT);
        assert_eq!(
            PageParams {
                page_size: Some(5000),
                page_token: None,
            }
            .page_size(),
            PAGE_SIZE_MAX
        );
        assert_eq!(
            PageParams {
                page_size: Some(25),
                page_token: None,
            }
            .page_size(),
            25
        );
    }

    #[test]
    fn cursor_round_trips_and_rejects_garbage() {
        let cursor = Cursor {
            created_at_ms: 1_700_000_000_000,
            id: "some-id".to_string(),
        };
        let token = cursor.encode();
        assert_eq!(Cursor::decode(&token).expect("decode must work"), cursor);
        assert!(Cursor::decode("!!!not-base64!!!").is_err());
        assert!(Cursor::decode("aGVsbG8=").is_err());
    }
}
