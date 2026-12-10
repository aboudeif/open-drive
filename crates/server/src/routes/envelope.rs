//! Response envelope middleware for the `/api/v1` mount (Phase 1,
//! item 1.1).
//!
//! This middleware layers only over the `/api/v1` nest and
//! re-wraps JSON bodies (routes outside it — `/healthz`, the public
//! share routes, the removed-`/v1` 404 — keep the bare standard
//! error body):
//!
//! - success: `{data: <body>, meta: {request_id, ...}}`. Paginated
//!   bodies (an object carrying `next_page_token` plus `items`,
//!   `rows` or `threads`) are unwrapped: the items move into `data`
//!   and the rest of the pagination fields move into `meta`.
//! - error (status >= 400): `{error: {code, message, details,
//!   request_id}}`. The `code` and `message` are taken from the
//!   handler's body when it is the standard `{"code","message"}`
//!   shape; otherwise the code falls back to a status-derived string
//!   and the message to the code. `details` is present only for
//!   `validation_failed`, where it carries `{"detail": <message_key>}`
//!   (the bare error body drops the detail — see
//!   [`AppError::error_body`]).
//!
//! Non-JSON bodies (downloads, thumbnails, folder ZIPs, CSV export,
//! tus protocol bodies) pass through unchanged, as do 204 responses
//! and `Content-Disposition: attachment` responses. The status and
//! all original headers are preserved (only `Content-Length` is
//! recomputed). Every response carries the request id in the
//! `X-Request-Id` header; the id is taken from the incoming header
//! when present, else generated, and is inserted into the request
//! headers so `request_meta` picks it up for audit correlation.

use axum::body::Body;
use axum::http::header::CONTENT_DISPOSITION;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use open_drive_core::Id;
use serde_json::Value;

const REQUEST_ID_HEADER: &str = "x-request-id";

/// Envelope middleware for the `/api/v1` nest only.
///
/// Guarantees an `X-Request-Id` on the request (from the header, or a
/// fresh [`Id`]) and echoes it on the response; re-wraps JSON bodies
/// as described in the module docs.
pub async fn api_envelope(request: Request<Body>, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let request_id = match parts
        .headers
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
    {
        Some(value) => value.to_string(),
        None => Id::new().0,
    };
    parts.headers.insert(
        REQUEST_ID_HEADER,
        HeaderValue::from_str(&request_id).unwrap_or_else(|_| HeaderValue::from_static("")),
    );
    let request = Request::from_parts(parts, body);
    let response = next.run(request).await;
    wrap_response(response, &request_id).await
}

/// Re-wrap one response under the `/api/v1` envelope. Non-JSON
/// bodies, 204s and attachment downloads pass through with only the
/// `X-Request-Id` header added.
async fn wrap_response(response: Response, request_id: &str) -> Response {
    let (mut parts, body) = response.into_parts();
    let mut headers = HeaderMap::new();
    std::mem::swap(&mut parts.headers, &mut headers);
    headers.insert(
        REQUEST_ID_HEADER,
        HeaderValue::from_str(request_id).unwrap_or_else(|_| HeaderValue::from_static("")),
    );
    let is_json = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.starts_with("application/json"))
        .unwrap_or(false);
    let is_attachment = headers.contains_key(CONTENT_DISPOSITION);
    if !is_json || is_attachment || parts.status == StatusCode::NO_CONTENT {
        parts.headers = headers;
        return Response::from_parts(parts, body);
    }
    let status = parts.status;
    let body = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(_) => {
            parts.headers = headers;
            return Response::from_parts(parts, Body::empty());
        }
    };
    let wrapped = match serde_json::from_slice::<Value>(&body) {
        Ok(value) => {
            if status.is_client_error() || status.is_server_error() {
                error_envelope(&value, status, request_id)
            } else {
                success_envelope(&value, request_id)
            }
        }
        Err(_) => {
            // A non-JSON body under a JSON content type: fall back to
            // the status-derived error envelope (status preserved).
            let code = error_code_for_status(status);
            serde_json::json!({
                "error": {
                    "code": code,
                    "message": code,
                    "request_id": request_id,
                }
            })
        }
    };
    let bytes = match serde_json::to_vec(&wrapped) {
        Ok(bytes) => bytes,
        Err(_) => {
            parts.headers = headers;
            return Response::from_parts(parts, Body::from(body));
        }
    };
    headers.remove(axum::http::header::CONTENT_LENGTH);
    headers.insert(
        axum::http::header::CONTENT_LENGTH,
        HeaderValue::from(bytes.len()),
    );
    parts.headers = headers;
    Response::from_parts(parts, Body::from(bytes))
}

/// Success envelope: `{data, meta: {request_id, ...}}`. A paginated
/// body (object with `next_page_token` plus `items`, `rows` or
/// `threads`) is unwrapped: the items become `data`, the remaining
/// pagination keys move into `meta`. (`threads` is the comment page's
/// key — without it the comment list would envelope as `data: null`
/// with the threads stranded in `meta`; Phase 1 Batch 5.)
fn success_envelope(body: &Value, request_id: &str) -> Value {
    if let Some(object) = body.as_object()
        && object.contains_key("next_page_token")
    {
        let (items_key, items) = if let Some(items) = object.get("items") {
            ("items", items.clone())
        } else if let Some(rows) = object.get("rows") {
            ("rows", rows.clone())
        } else if let Some(threads) = object.get("threads") {
            ("threads", threads.clone())
        } else {
            ("items", Value::Null)
        };
        let mut meta = serde_json::Map::new();
        for (key, value) in object {
            if key != items_key {
                meta.insert(key.clone(), value.clone());
            }
        }
        meta.insert(
            "request_id".to_string(),
            Value::String(request_id.to_string()),
        );
        return serde_json::json!({
            "data": items,
            "meta": Value::Object(meta),
        });
    }
    serde_json::json!({
        "data": body,
        "meta": { "request_id": request_id },
    })
}

/// Error envelope: `{error: {code, message, details, request_id}}`.
/// The handler body's `code`/`message` are kept when present;
/// `details` appears only for `validation_failed` (carrying the
/// message key, which the bare error body drops).
fn error_envelope(body: &Value, status: StatusCode, request_id: &str) -> Value {
    let code = body
        .get("code")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| error_code_for_status(status).to_string());
    let message = body
        .get("message")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| code.clone());
    let mut error = serde_json::json!({
        "code": code,
        "message": message,
        "request_id": request_id,
    });
    if code == "validation_failed"
        && let Some(detail) = body.get("message").and_then(Value::as_str)
    {
        error.as_object_mut().expect("error object").insert(
            "details".to_string(),
            serde_json::json!({ "detail": detail }),
        );
    }
    serde_json::json!({ "error": error })
}

/// Status-derived error code for a body that carries no code of its
/// own (e.g. an axum rejection or a non-JSON error under `/api/v1`).
fn error_code_for_status(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::CONFLICT => "conflict",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::UNPROCESSABLE_ENTITY => "unprocessable_entity",
        StatusCode::TOO_MANY_REQUESTS => "too_many_requests",
        StatusCode::SERVICE_UNAVAILABLE => "unavailable",
        _ => "internal_error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_envelope_wraps_bare_body() {
        let body = serde_json::json!({ "id": "f1", "name": "a.txt" });
        let wrapped = success_envelope(&body, "req-1");
        assert_eq!(wrapped["data"], body);
        assert_eq!(wrapped["meta"]["request_id"], "req-1");
    }

    #[test]
    fn success_envelope_unwraps_paginated_bodies() {
        let body = serde_json::json!({
            "items": [1, 2],
            "next_page_token": "tok",
            "page_size": 2,
        });
        let wrapped = success_envelope(&body, "req-1");
        assert_eq!(wrapped["data"], serde_json::json!([1, 2]));
        assert_eq!(wrapped["meta"]["next_page_token"], "tok");
        assert_eq!(wrapped["meta"]["page_size"], 2);
        assert_eq!(wrapped["meta"]["request_id"], "req-1");
    }

    #[test]
    fn success_envelope_unwraps_rows_bodies() {
        let body = serde_json::json!({
            "rows": [1],
            "next_page_token": null,
            "page_size": 1,
        });
        let wrapped = success_envelope(&body, "req-1");
        assert_eq!(wrapped["data"], serde_json::json!([1]));
        assert!(wrapped["meta"]["next_page_token"].is_null());
    }

    #[test]
    fn success_envelope_unwraps_threads_bodies() {
        // The comment page keys its rows `threads`; without this the
        // list would envelope as `data: null` (Phase 1 Batch 5).
        let body = serde_json::json!({
            "threads": [{"comment": {"id": "c1"}}],
            "unread_count": 1,
            "next_page_token": null,
        });
        let wrapped = success_envelope(&body, "req-1");
        assert_eq!(
            wrapped["data"],
            serde_json::json!([{"comment": {"id": "c1"}}])
        );
        assert_eq!(wrapped["meta"]["unread_count"], 1);
        assert!(wrapped["meta"]["next_page_token"].is_null());
    }

    #[test]
    fn error_envelope_keeps_code_and_message() {
        let body = serde_json::json!({ "code": "not_found", "message": "not_found" });
        let wrapped = error_envelope(&body, StatusCode::NOT_FOUND, "req-1");
        assert_eq!(wrapped["error"]["code"], "not_found");
        assert_eq!(wrapped["error"]["message"], "not_found");
        assert_eq!(wrapped["error"]["request_id"], "req-1");
        assert!(wrapped["error"].get("details").is_none());
    }

    #[test]
    fn error_envelope_adds_details_for_validation_failed() {
        let body = serde_json::json!({
            "code": "validation_failed",
            "message": "list.invalid_sort",
        });
        let wrapped = error_envelope(&body, StatusCode::BAD_REQUEST, "req-1");
        assert_eq!(wrapped["error"]["details"]["detail"], "list.invalid_sort");
    }

    #[test]
    fn error_envelope_falls_back_to_status_code() {
        let body = serde_json::json!({ "unexpected": true });
        let wrapped = error_envelope(&body, StatusCode::NOT_FOUND, "req-1");
        assert_eq!(wrapped["error"]["code"], "not_found");
        assert_eq!(wrapped["error"]["message"], "not_found");
    }

    #[test]
    fn error_code_for_status_maps_common_statuses() {
        assert_eq!(
            error_code_for_status(StatusCode::BAD_REQUEST),
            "bad_request"
        );
        assert_eq!(
            error_code_for_status(StatusCode::INTERNAL_SERVER_ERROR),
            "internal_error"
        );
    }
}
