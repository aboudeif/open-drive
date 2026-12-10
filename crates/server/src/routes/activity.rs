//! Activity routes (doc 02 FR-L1, FR-L6, FR-L7; doc 03 §5).
//!
//! - `GET /api/v1/files/{id}/activity` — per-file timeline (query:
//!   `category`, `actor_id`, `page_size`, `page_token`). Rows are
//!   `{key, params}` structures, never raw stored payloads.
//! - `GET /api/v1/activity` — comprehensive log (query: `actor_id`,
//!   `action`, `resource_id`, `from`, `to`, `page_size`, `page_token`).
//!   Users see only their own rows; admins see all (enforced in SQL).
//! - `GET /api/v1/activity/export?format=csv|json` — admin-only export.
//!   Exporting writes a `system.log_exported` audit event.
//! - `GET /api/v1/activity/categories` — the event categories with at
//!   least one visible event for the caller (FL-36 "final look"), so
//!   the frontend only offers filters that match something.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;

use crate::state::AppState;
use open_drive_core::error::AppResult;
use open_drive_core::services::activity::{
    ActivityCursor, ExportFormat, LogFilters, TimelineFilters, export_log, list_file_timeline,
    list_log, list_present_categories,
};
use open_drive_core::types::{PageParams, SortOrder};

use super::auth::{CurrentUser, error_response, request_meta};

/// Default export format when the `format` query parameter is absent.
const DEFAULT_EXPORT_FORMAT: &str = "csv";

/// Build the activity router.
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/files/{id}/activity", get(file_timeline_handler))
        .route("/activity", get(log_handler))
        .route("/activity/export", get(export_handler))
        .route("/activity/categories", get(categories_handler))
}

/// `GET /api/v1/activity/categories` — the event categories with at
/// least one visible event for the caller (FL-36). Same scoping as
/// the log list: non-admin callers see only categories of their own
/// events. Response: `{"categories": [...]}` (sorted).
async fn categories_handler(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<serde_json::Value>> {
    let categories = list_present_categories(&state.db, &user.as_actor()).await?;
    Ok(Json(serde_json::json!({ "categories": categories })))
}

/// Timeline query: filter chips + cursor pagination.
#[derive(Debug, Deserialize)]
pub struct TimelineQuery {
    pub category: Option<String>,
    pub actor_id: Option<String>,
    /// Sort direction: `asc` / `desc` (default).
    pub order: Option<String>,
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
    let order = match query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let filters = TimelineFilters {
        category: query.category.as_deref(),
        actor_id: query.actor_id.as_deref(),
        order,
    };
    let page = list_file_timeline(
        &state.db,
        &user.as_actor(),
        &file_id,
        &filters,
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
    pub category: Option<String>,
    pub target_type: Option<String>,
    /// Sort direction: `asc` / `desc` (default).
    pub order: Option<String>,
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
    let order = match query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let filters = LogFilters {
        actor_id: query.actor_id,
        action: query.action,
        resource_id: query.resource_id,
        from_ms: query.from,
        to_ms: query.to,
        category: query.category,
        target_type: query.target_type,
    };
    let page = list_log(
        &state.db,
        &user.as_actor(),
        &filters,
        page_size,
        order,
        cursor,
    )
    .await?;
    Ok(Json(serde_json::to_value(page)?))
}

/// Export query: same filters as the log, plus the format.
#[derive(Debug, Deserialize)]
pub struct ExportQuery {
    pub format: Option<String>,
    pub actor_id: Option<String>,
    pub action: Option<String>,
    pub resource_id: Option<String>,
    pub category: Option<String>,
    pub target_type: Option<String>,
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
    let format =
        match ExportFormat::from_db_value(query.format.as_deref().unwrap_or(DEFAULT_EXPORT_FORMAT))
        {
            Ok(format) => format,
            Err(err) => return error_response(err),
        };
    let filters = LogFilters {
        actor_id: query.actor_id,
        action: query.action,
        resource_id: query.resource_id,
        from_ms: query.from,
        to_ms: query.to,
        category: query.category,
        target_type: query.target_type,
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
