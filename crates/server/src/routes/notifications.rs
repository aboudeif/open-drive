//! Notification routes (`/api/v1/notifications`).
//!
//! Exposes the in-app comment notifications stored by `open_drive_core::services::notifications`:
//! - `GET /api/v1/notifications` — cursor-paginated list of notifications
//! - `GET /api/v1/notifications/unread-count` — unread notification count
//! - `POST /api/v1/notifications/{id}/read` — mark one notification read
//! - `POST /api/v1/notifications/read-all` — mark all notifications read
//! - `GET /api/v1/notifications/preferences` — per-kind notification
//!   preferences (FL-34 "final look"): every kind with its effective
//!   setting (enabled by default; only opt-outs are stored)
//! - `PATCH /api/v1/notifications/preferences` — set per-kind
//!   preferences (`{"preferences": [{"kind": ..., "enabled": ...}]}`);
//!   unknown kinds are a validation error

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::state::AppState;
use open_drive_core::error::{AppError, AppResult};
use open_drive_core::services::notifications::{
    SetPreferencesRequest, get_notification_preferences, list_notifications, mark_all_read,
    mark_notification_read, set_notification_preferences, unread_count,
};
use open_drive_core::types::{PageParams, SortOrder};

use super::auth::CurrentUser;

pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/notifications", get(list_handler))
        .route("/notifications/unread-count", get(unread_count_handler))
        .route("/notifications/read-all", post(read_all_handler))
        .route("/notifications/{id}/read", post(read_one_handler))
        .route(
            "/notifications/preferences",
            get(preferences_handler).patch(set_preferences_handler),
        )
}

/// `GET /api/v1/notifications/preferences` — the caller's per-kind
/// notification preferences (FL-34). Response:
/// `{"preferences": [{"kind": ..., "enabled": ...}, ...]}`.
async fn preferences_handler(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<serde_json::Value>> {
    let preferences = get_notification_preferences(&state.db, &user.id).await?;
    Ok(Json(json!({ "preferences": preferences })))
}

/// `PATCH /api/v1/notifications/preferences` — set per-kind
/// notification preferences (FL-34). Kinds absent from the request
/// keep their current setting; unknown kinds are a validation error.
/// Returns the full effective preference list, like the GET.
async fn set_preferences_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(req): Json<SetPreferencesRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let preferences = set_notification_preferences(&state.db, &user.id, &req).await?;
    Ok(Json(json!({ "preferences": preferences })))
}

#[derive(Debug, Deserialize)]
struct NotificationsQuery {
    sort: Option<String>,
    order: Option<String>,
    page_size: Option<u32>,
    page_token: Option<String>,
}

async fn list_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<NotificationsQuery>,
) -> AppResult<Json<serde_json::Value>> {
    if let Some(sort) = query.sort.as_deref()
        && sort != "created_at"
    {
        return Err(AppError::validation_failed("list.invalid_sort"));
    }
    let params = PageParams {
        page_size: query.page_size,
        page_token: query.page_token,
    };
    let order = match query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let page = list_notifications(&state.db, &user.id, &params, order).await?;
    let unread = unread_count(&state.db, &user.id).await?;
    Ok(Json(json!({
        "items": page.items,
        "next_page_token": page.next_page_token,
        "unread_count": unread,
    })))
}

async fn unread_count_handler(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<serde_json::Value>> {
    let count = unread_count(&state.db, &user.id).await?;
    Ok(Json(json!({ "unread_count": count })))
}

async fn read_one_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    mark_notification_read(&state.db, &user.id, &id).await?;
    Ok(Json(json!({ "id": id, "is_read": true })))
}

async fn read_all_handler(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<serde_json::Value>> {
    let marked = mark_all_read(&state.db, &user.id).await?;
    Ok(Json(json!({ "marked_read": marked })))
}
