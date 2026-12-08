//! Activity routes (doc 02 FR-L1, FR-L6, FR-L7; doc 03 §5).
//!
//! - `GET /v1/files/{id}/activity` — per-file timeline (query:
//!   `category`, `actor_id`, `page_size`, `page_token`). Rows are
//!   `{key, params}` structures, never raw stored payloads.
//! - `GET /v1/activity` — comprehensive log (query: `actor_id`,
//!   `action`, `resource_id`, `from`, `to`, `page_size`, `page_token`).
//!   Users see only their own rows; admins see all (enforced in SQL).
//! - `GET /v1/activity/export?format=csv|json` — admin-only export.
//!   Exporting writes a `system.log_exported` audit event.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;

use crate::state::AppState;
use open_drive_core::error::AppResult;
use open_drive_core::services::activity::{
    ActivityCursor, ExportFormat, LogFilters, export_log, list_file_timeline, list_log,
};
use open_drive_core::types::PageParams;

use super::auth::{CurrentUser, error_response, request_meta};

/// Default export format when the `format` query parameter is absent.
const DEFAULT_EXPORT_FORMAT: &str = "csv";

/// Build the activity router.
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/files/{id}/activity", get(file_timeline_handler))
        .route("/v1/activity", get(log_handler))
        .route("/v1/activity/export", get(export_handler))
}

/// Timeline query: filter chips + cursor pagination.
#[derive(Debug, Deserialize)]
pub struct TimelineQuery {
    pub category: Option<String>,
    pub actor_id: Option<String>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

async fn file_timeline_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(file_id): Path<String>,
    Query(query): Query<TimelineQuery>,
) -> AppResult<Json<serde_json::Value>> {
    let params = PageParams {
        page_size: query.page_size,
        page_token: query.page_token,
    };
    let page_size = params.page_size();
    let cursor = match &params.page_token {
        Some(token) => Some(ActivityCursor::decode(token)?),
        None => None,
    };
    let page = list_file_timeline(
        &state.db,
        &user.as_actor(),
        &file_id,
        query.category.as_deref(),
        query.actor_id.as_deref(),
        page_size,
        cursor,
    )
    .await?;
    Ok(Json(serde_json::to_value(page)?))
}

/// Comprehensive-log query (FR-L6). `from` / `to` are epoch
/// milliseconds (UTC, server time — never client time, FR-L3).
#[derive(Debug, Deserialize)]
pub struct LogQuery {
    pub actor_id: Option<String>,
    pub action: Option<String>,
    pub resource_id: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

async fn log_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<LogQuery>,
) -> AppResult<Json<serde_json::Value>> {
    let params = PageParams {
        page_size: query.page_size,
        page_token: query.page_token,
    };
    let page_size = params.page_size();
    let cursor = match &params.page_token {
        Some(token) => Some(ActivityCursor::decode(token)?),
        None => None,
    };
    let filters = LogFilters {
        actor_id: query.actor_id,
        action: query.action,
        resource_id: query.resource_id,
        from_ms: query.from,
        to_ms: query.to,
    };
    let page = list_log(&state.db, &user.as_actor(), &filters, page_size, cursor).await?;
    Ok(Json(serde_json::to_value(page)?))
}

/// Export query: same filters as the log, plus the format.
#[derive(Debug, Deserialize)]
pub struct ExportQuery {
    pub format: Option<String>,
    pub actor_id: Option<String>,
    pub action: Option<String>,
    pub resource_id: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
}

async fn export_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Query(query): Query<ExportQuery>,
) -> Response {
    let meta = request_meta(&headers);
    let format = match query.format.as_deref().unwrap_or(DEFAULT_EXPORT_FORMAT) {
        value => match ExportFormat::from_db_value(value) {
            Ok(format) => format,
            Err(err) => return error_response(err),
        },
    };
    let filters = LogFilters {
        actor_id: query.actor_id,
        action: query.action,
        resource_id: query.resource_id,
        from_ms: query.from,
        to_ms: query.to,
    };
    match export_log(&state.db, &user.as_actor(), &filters, format, &meta).await {
        Ok(exported) => {
            let content_disposition = format!("attachment; filename=\"{}\"", exported.filename);
            (
                axum::http::StatusCode::OK,
                [
                    (header::CONTENT_TYPE, exported.content_type),
                    (header::CONTENT_DISPOSITION, content_disposition.as_str()),
                ],
                axum::body::Body::from(exported.bytes),
            )
                .into_response()
        }
        Err(err) => error_response(err),
    }
}
