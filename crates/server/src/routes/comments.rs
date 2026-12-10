//! Comment + notification routes (doc 02 FR-M1–M8; doc 03 §5).
//!
//! - `GET /api/v1/files/{id}/comments` — threads (query: `page_size`,
//!   `page_token`, `include_deleted`).
//! - `POST /api/v1/files/{id}/comments` — top-level comment.
//! - `POST /api/v1/files/{id}/comments/{comment_id}/replies` — reply, or
//!   `{"action": "resolve" | "reopen"}` (FR-M3: resolve/reopen is an
//!   action on a reply, never a direct PATCH of `resolved`).
//! - `PATCH /api/v1/files/{id}/comments/{comment_id}` — edit (author only).
//! - `DELETE /api/v1/files/{id}/comments/{comment_id}` — soft delete
//!   (author, or file owner / admin for moderation).
//! - `GET /api/v1/notifications` — the caller's notifications.
//! - `POST /api/v1/notifications/{id}/read` — mark one read.
//! - `POST /api/v1/notifications/read-all` — mark all read.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;

use crate::state::AppState;
use open_drive_core::error::{AppError, AppResult};
use open_drive_core::services::comments::{
    CreateCommentRequest, EditCommentRequest, ReplyRequest, create_comment, create_reply,
    delete_comment, edit_comment, list_comments, mark_comments_read,
};
use open_drive_core::services::notifications::{
    list_notifications, mark_all_read, mark_notification_read, unread_count,
};
use open_drive_core::types::{PageParams, SortOrder};

use super::auth::{CurrentUser, request_meta};

/// Build the comments + notifications router.
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/files/{id}/comments",
            get(list_comments_handler).post(create_comment_handler),
        )
        .route(
            "/files/{id}/comments/{comment_id}/replies",
            post(create_reply_handler),
        )
        .route(
            "/files/{id}/comments/read",
            post(mark_comments_read_handler),
        )
        .route(
            "/files/{id}/comments/{comment_id}",
            patch(edit_comment_handler).delete(delete_comment_handler),
        )
        .route("/notifications", get(list_notifications_handler))
        .route("/notifications/{id}/read", post(mark_read_handler))
        .route("/notifications/read-all", post(mark_all_read_handler))
}

/// Listing query: cursor pagination plus the tombstone flag.
#[derive(Debug, Deserialize)]
pub struct ListCommentsQuery {
    pub sort: Option<String>,
    pub order: Option<String>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
    #[serde(default)]
    pub include_deleted: bool,
}

async fn list_comments_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(file_id): Path<String>,
    Query(query): Query<ListCommentsQuery>,
) -> AppResult<Json<serde_json::Value>> {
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
    let page = list_comments(
        &state.db,
        &user.as_actor(),
        &file_id,
        &params,
        query.include_deleted,
        order,
    )
    .await?;
    Ok(Json(serde_json::to_value(page)?))
}

async fn create_comment_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(file_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<CreateCommentRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let comment = create_comment(&state.db, &user.as_actor(), &file_id, &req, &meta).await?;
    Ok(Json(serde_json::to_value(comment)?))
}

async fn create_reply_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((file_id, comment_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(req): Json<ReplyRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let comment = create_reply(
        &state.db,
        &user.as_actor(),
        &file_id,
        &comment_id,
        &req,
        &meta,
    )
    .await?;
    Ok(Json(serde_json::to_value(comment)?))
}

/// `POST /api/v1/files/{id}/comments/read` body: the newest comment the
/// caller has seen. Advances their read marker (FR-M5).
#[derive(Debug, Deserialize)]
pub struct MarkCommentsReadRequest {
    pub last_read_comment_id: String,
}

async fn mark_comments_read_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(file_id): Path<String>,
    Json(req): Json<MarkCommentsReadRequest>,
) -> AppResult<Json<serde_json::Value>> {
    mark_comments_read(
        &state.db,
        &user.as_actor(),
        &file_id,
        &req.last_read_comment_id,
    )
    .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn edit_comment_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((file_id, comment_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(req): Json<EditCommentRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let comment = edit_comment(
        &state.db,
        &user.as_actor(),
        &file_id,
        &comment_id,
        &req,
        &meta,
    )
    .await?;
    Ok(Json(serde_json::to_value(comment)?))
}

async fn delete_comment_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((file_id, comment_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let comment = delete_comment(&state.db, &user.as_actor(), &file_id, &comment_id, &meta).await?;
    Ok(Json(serde_json::to_value(comment)?))
}

/// Notifications listing query: cursor pagination + sort.
#[derive(Debug, Deserialize)]
pub struct ListNotificationsQuery {
    pub sort: Option<String>,
    pub order: Option<String>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

async fn list_notifications_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ListNotificationsQuery>,
) -> AppResult<Json<serde_json::Value>> {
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
    let page = list_notifications(&state.db, &user.id, &params, order).await?;
    let unread = unread_count(&state.db, &user.id).await?;
    Ok(Json(serde_json::json!({
        "items": page.items,
        "next_page_token": page.next_page_token,
        "unread_count": unread,
    })))
}

async fn mark_read_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(notification_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    mark_notification_read(&state.db, &user.id, &notification_id).await?;
    Ok(Json(
        serde_json::json!({ "id": notification_id, "is_read": true }),
    ))
}

async fn mark_all_read_handler(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<serde_json::Value>> {
    let marked = mark_all_read(&state.db, &user.id).await?;
    Ok(Json(serde_json::json!({ "marked_read": marked })))
}
