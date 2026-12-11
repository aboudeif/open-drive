//! `/api/v1`-only routes (Phase 1).
//!
//! The shared API routes (favorites, search, activity, …) are mounted
//! under `/api/v1` by `app::build_router` (via their `routes_api_v1`
//! where the paths differ, else `routes`); this module holds only the
//! endpoints that exist under `/api/v1` and nowhere else:
//!
//! - `GET /api/v1/nodes`, `GET /api/v1/nodes/{id}`,
//!   `PATCH /api/v1/nodes/{id}`, `DELETE /api/v1/nodes/{id}` — the
//!   file/folder resources, renamed from `/files…` (Batch 1.5).
//! - `POST /api/v1/nodes/{id}/move` — move a file or folder (1.6).
//! - `GET /api/v1/nodes/{id}/path` — breadcrumb path, root first (1.6).
//! - `POST /api/v1/folders` — dedicated folder creation (Batch 1.5).
//! - `GET /api/v1/trash`, `POST /api/v1/trash/{id}/restore`,
//!   `DELETE /api/v1/trash/{id}` — trash routes (Batch 1.5); the
//!   `?trash=true` / `?permanent=true` flag forms on the removed
//!   `/v1/files` list are gone with the `/v1` mount (Phase 1, Batch 6).
//! - `POST /api/v1/trash/restore`, `POST /api/v1/trash/delete` —
//!   bulk trash restore / permanent delete (FL-23 "final look"): an
//!   id list, one transaction + one event per item, per-item results.
//! - `POST /api/v1/nodes/download-zip` — multi-node ZIP download
//!   (FL-26 "final look"): selected files + folder subtrees, streamed
//!   as one `download.zip` attachment.
//! - `GET /api/v1/activity/{id}` — one log event (1.7).
//! - `PATCH /api/v1/nodes/{id}/classification` — set one file's
//!   classification label (review-fix round, item 1); the handler
//!   lives in `routes::classifications`.
//! - `POST /api/v1/nodes/{id}/comments/mark-read` — advance the
//!   caller's comment read marker for a node (review-fix round,
//!   audit 4c); the same operation exists under the legacy files
//!   prefix as `POST /api/v1/files/{id}/comments/read`.
//! - `GET /api/v1/shares` — the caller's own share links (1.8).
//! - `GET /api/v1/jobs/{id}` — one of the caller's own background jobs
//!   (Phase 2 item 2.7).
//! - `GET /api/v1/jobs` — the caller's own background jobs, optionally
//!   filtered by `status` (Phase 2 item 2.7).
//!
//! The handlers themselves live in `routes::files` (nodes, folders,
//! trash); only the paths differ.
//! Responses here are bare JSON like everywhere else; the
//! `{data, meta}` / `{error}` envelope is applied by the
//! [`envelope::api_envelope`] middleware that layers over the
//! `/api/v1` nest.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;

use crate::state::AppState;
use open_drive_core::error::{AppError, AppResult};
use open_drive_core::jobs::{JobDto, JobStatus};
use open_drive_core::services::activity::get_log_event;
use open_drive_core::services::comments::mark_comments_read;
use open_drive_core::services::files::{
    ListItem, enrich_file_favorites, enrich_folder_aggregates, enrich_folder_favorites, move_node,
    node_path,
};
use open_drive_core::services::shares::list_shares_for_user;
use open_drive_core::types::{Cursor, PageParams, SortOrder};

use super::auth::{CurrentUser, request_meta};
use super::classifications::patch_classification_handler;
use super::comments::MarkCommentsReadRequest;
use super::files::{
    bulk_delete_trash_handler, bulk_restore_trash_handler, create_folder_handler, delete_handler,
    download_zip_handler, get_item_handler, list_files_handler, list_trash_handler, patch_handler,
    permanent_delete_handler, restore_handler,
};

/// Build the `/api/v1`-only router. Paths are relative; the router
/// is merged into the `/api/v1` nest by `app::build_router`.
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/nodes", get(list_files_handler))
        .route(
            "/nodes/{id}",
            get(get_item_handler)
                .patch(patch_handler)
                .delete(delete_handler),
        )
        .route("/nodes/{id}/move", post(move_node_handler))
        .route("/nodes/{id}/path", get(node_path_handler))
        .route(
            "/nodes/{id}/classification",
            patch(patch_classification_handler),
        )
        .route(
            "/nodes/{id}/comments/mark-read",
            post(mark_node_comments_read_handler),
        )
        .route("/nodes/download-zip", post(download_zip_handler))
        .route("/folders", post(create_folder_handler))
        .route("/trash", get(list_trash_handler))
        .route("/trash/{id}/restore", post(restore_handler))
        .route("/trash/{id}", delete(permanent_delete_handler))
        .route("/trash/restore", post(bulk_restore_trash_handler))
        .route("/trash/delete", post(bulk_delete_trash_handler))
        .route("/activity/{id}", get(activity_event_handler))
        .route("/shares", get(list_own_shares_handler))
        .route("/jobs/{id}", get(job_handler))
        .route("/jobs", get(list_jobs_handler))
}

/// Move body: `{"parent_id": <folder id | null>, "base_version": n}`.
/// The `parent_id` key is required; `null` moves the node to the root
/// folder. `base_version` is the optimistic-concurrency guard (the
/// same value `PATCH /files/{id}` takes).
#[derive(Debug, Deserialize)]
pub struct MoveRequest {
    /// `None` = key absent; `Some(None)` = `null` (root folder);
    /// `Some(Some(id))` = target folder. The custom deserializer is
    /// needed because serde maps JSON `null` to `None` for any
    /// `Option` field, which would erase the null-vs-absent
    /// distinction this endpoint relies on.
    #[serde(default, deserialize_with = "deserialize_parent_id")]
    pub parent_id: Option<Option<String>>,
    pub base_version: i64,
}

/// Deserialize `parent_id`: `null` → `Some(None)` (root), a string →
/// `Some(Some(id))`, anything else → error. A missing key never
/// reaches this function (`#[serde(default)]` supplies `None`).
fn deserialize_parent_id<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Null => Ok(Some(None)),
        serde_json::Value::String(id) => Ok(Some(Some(id))),
        _ => Err(serde::de::Error::custom(
            "parent_id must be a folder id or null",
        )),
    }
}

/// `POST /api/v1/nodes/{id}/move` — move a file or folder to another
/// folder (1.6). Moving to the node's current parent is a no-op that
/// returns the node unchanged (no version bump). The response is the
/// moved node, enriched like `GET /files/{id}`.
async fn move_node_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<MoveRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let parent_id = match req.parent_id {
        Some(parent_id) => parent_id,
        None => return Err(AppError::validation_failed("node.invalid_move")),
    };
    let mut item = move_node(
        &state.db,
        &user.as_actor(),
        &meta,
        &id,
        parent_id.as_deref(),
        req.base_version,
    )
    .await?;
    match &mut item {
        ListItem::File(file) => {
            enrich_file_favorites(&state.db, &user.id, std::slice::from_mut(file)).await?;
        }
        ListItem::Folder(folder) => {
            enrich_folder_aggregates(&state.db, &user.id, std::slice::from_mut(folder), false)
                .await?;
            enrich_folder_favorites(&state.db, &user.id, std::slice::from_mut(folder)).await?;
        }
    }
    Ok(Json(serde_json::to_value(item)?))
}

/// `POST /api/v1/nodes/{id}/comments/mark-read` — advance the
/// caller's comment read marker for a node (audit 4c / FR-M5). Body:
/// `{"last_read_comment_id": "<comment id>"}`. Forward only: an
/// older comment id is accepted but leaves the marker unchanged.
/// 404 when the node or the comment does not exist. The same
/// operation exists under the files prefix as
/// `POST /api/v1/files/{id}/comments/read`.
async fn mark_node_comments_read_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
    Json(req): Json<MarkCommentsReadRequest>,
) -> AppResult<Json<serde_json::Value>> {
    mark_comments_read(&state.db, &user.as_actor(), &id, &req.last_read_comment_id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `GET /api/v1/nodes/{id}/path` — breadcrumb path for a file or
/// folder (1.6): the root folder first, the node itself last.
async fn node_path_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let segments = node_path(&state.db, &user.as_actor(), &id).await?;
    Ok(Json(serde_json::to_value(segments)?))
}

/// `GET /api/v1/activity/{id}` — one log event by id (1.7).
/// Non-admin callers see only their own rows; any other id is
/// `NotFound` (no existence oracle).
async fn activity_event_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let event = get_log_event(&state.db, &user.as_actor(), &id).await?;
    Ok(Json(serde_json::to_value(event)?))
}

/// Own-shares query: cursor pagination plus sort direction
/// (`asc` / `desc`, default). The only sort key is `created_at`.
#[derive(Debug, Deserialize)]
pub struct OwnSharesQuery {
    /// Sort direction: `asc` / `desc` (default).
    pub order: Option<String>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

/// `GET /api/v1/shares` — the caller's own share links (1.8),
/// newest first by default. Even an admin sees only the links they
/// created.
async fn list_own_shares_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<OwnSharesQuery>,
) -> AppResult<Json<serde_json::Value>> {
    let params = PageParams {
        page_size: query.page_size,
        page_token: query.page_token,
    };
    let page_size = params.page_size();
    let cursor = match &params.page_token {
        Some(token) => Some(Cursor::decode(token)?),
        None => None,
    };
    let order = match query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let page = list_shares_for_user(&state.db, &user.as_actor(), page_size, order, cursor).await?;
    Ok(Json(serde_json::to_value(page)?))
}

/// `GET /api/v1/jobs/{id}` — one of the caller's own background jobs
/// (Phase 2 item 2.7). Another user's job — including an owner-less
/// system job — is `NotFound` (no existence oracle).
async fn job_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let job = state.jobs.get_job_for_user(&user.as_actor(), &id).await?;
    Ok(Json(serde_json::to_value(JobDto::from(&job))?))
}

/// Own-jobs query: optional `status` filter (validated against
/// `JobStatus`), cursor pagination plus sort direction (`asc` /
/// `desc`, default). The only sort key is `created_at`.
#[derive(Debug, Deserialize)]
pub struct OwnJobsQuery {
    /// Status filter: `pending` / `running` / `completed` / `failed` /
    /// `dead`. Anything else is a validation error, never a silent
    /// default or an unfiltered list.
    pub status: Option<String>,
    pub order: Option<String>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

/// `GET /api/v1/jobs` — the caller's own background jobs (Phase 2
/// item 2.7), newest first by default. Even an admin sees only the
/// jobs they own; system jobs (no owner) are never listed here.
async fn list_jobs_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<OwnJobsQuery>,
) -> AppResult<Json<serde_json::Value>> {
    let params = PageParams {
        page_size: query.page_size,
        page_token: query.page_token,
    };
    let page_size = params.page_size();
    let cursor = params.cursor()?;
    let order = match query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let status = match query.status.as_deref() {
        Some(value) => Some(JobStatus::from_db_value(value)?),
        None => None,
    };
    let page = state
        .jobs
        .list_jobs_for_user(&user.as_actor(), status, page_size, order, cursor)
        .await?;
    Ok(Json(serde_json::to_value(page)?))
}
