//! Classification lists + per-file classification (review-fix round,
//! item 1).
//!
//! - `GET /api/v1/classifications` — the editable label lists
//!   (`images` / `videos`), deployment-wide (ND-03).
//! - `PUT /api/v1/classifications` — replace both lists. Validated
//!   (1–20 labels per list, 1–40 chars each, unique within a list);
//!   renames re-point files carrying the old label, deletions move
//!   them to the new default label. Rate-limited on its own key at
//!   the search budget (120/minute per user).
//! - `PATCH /api/v1/nodes/{id}/classification` — set one file's label
//!   (422 when the label is not in the current list for that media).
//!   The route is registered in `routes::api_v1`, next to the other
//!   node routes; the handler lives here.
//!
//! Thin translation layer: no business rule lives in a handler — the
//! lists, validation and re-pointing all live in
//! `open-drive-core`'s classifications service.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use open_drive_core::error::AppResult;
use open_drive_core::services::classifications::{
    ClassificationLists, get_classification_lists, set_file_classification,
    update_classification_lists,
};

use crate::routes::rate_limit::{check_classifications, rate_limited_response};
use crate::state::AppState;

use super::auth::CurrentUser;

/// Build the classifications router. Paths are relative; the router
/// is merged into the `/api/v1` nest by `app::build_router`.
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new().route("/classifications", get(get_handler).put(put_handler))
}

/// `GET /api/v1/classifications` — the current label lists (defaults
/// when nothing is stored yet). Authenticated, but the lists are
/// deployment-wide, so no per-user input is needed.
async fn get_handler(
    State(state): State<AppState>,
    _user: CurrentUser,
) -> AppResult<Json<serde_json::Value>> {
    let lists = get_classification_lists(&state.db).await?;
    Ok(Json(json!({
        "images": lists.images,
        "videos": lists.videos,
    })))
}

/// `PUT /api/v1/classifications` — replace both label lists and
/// return the saved lists.
async fn put_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<ClassificationLists>,
) -> AppResult<Response> {
    if let Some(retry_after) = check_classifications(&state, &user.id) {
        return Ok(rate_limited_response(retry_after));
    }
    let lists = update_classification_lists(&state.db, &body).await?;
    Ok(Json(json!({
        "images": lists.images,
        "videos": lists.videos,
    }))
    .into_response())
}

/// Body for `PATCH /api/v1/nodes/{id}/classification`.
#[derive(Debug, Deserialize)]
pub struct PatchClassificationRequest {
    /// `images` or `videos`.
    pub media: String,
    /// A label from the current list for that media.
    pub classification: String,
}

/// `PATCH /api/v1/nodes/{id}/classification` — set one file's label
/// and return the updated node.
pub async fn patch_classification_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
    Json(body): Json<PatchClassificationRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let node = set_file_classification(
        &state.db,
        &user.as_actor(),
        &id,
        &body.media,
        &body.classification,
    )
    .await?;
    Ok(Json(serde_json::to_value(node)?))
}
