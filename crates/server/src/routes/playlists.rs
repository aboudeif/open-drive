//! Playlist endpoints (review-fix round, item 7e).
//!
//! - `GET /api/v1/playlists` — the caller's playlists.
//! - `POST /api/v1/playlists` — create one (`{"name": "..."}`).
//! - `GET /api/v1/playlists/{id}` — one playlist with its files.
//! - `DELETE /api/v1/playlists/{id}` — delete one.
//! - `POST /api/v1/playlists/{id}/files` — add a file
//!   (`{"file_id": "..."}`; audio files only, idempotent).
//! - `DELETE /api/v1/playlists/{id}/files/{file_id}` — remove a file.
//!
//! Thin translation layer: no business rule lives in a handler —
//! ownership, the audio-only rule and ordering all live in
//! `open-drive-core`'s playlists service.

use axum::extract::{Path, State};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;

use open_drive_core::error::AppResult;
use open_drive_core::services::playlists::{
    add_file_to_playlist, create_playlist, delete_playlist, get_playlist, list_playlists,
    remove_file_from_playlist,
};

use crate::state::AppState;

use super::auth::CurrentUser;

/// Build the playlists router. Paths are relative; the router is
/// merged into the `/api/v1` nest by `app::build_router`.
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/playlists", get(list_handler).post(create_handler))
        .route("/playlists/{id}", get(get_handler).delete(delete_handler))
        .route("/playlists/{id}/files", post(add_file_handler))
        .route(
            "/playlists/{id}/files/{file_id}",
            delete(remove_file_handler),
        )
}

/// `GET /api/v1/playlists` — the caller's playlists, newest first.
async fn list_handler(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<serde_json::Value>> {
    let playlists = list_playlists(&state.db, &user.as_actor()).await?;
    Ok(Json(serde_json::to_value(playlists)?))
}

/// Body for `POST /api/v1/playlists`.
#[derive(Debug, Deserialize)]
struct CreatePlaylistRequest {
    name: String,
}

/// `POST /api/v1/playlists` — create a playlist and return it.
async fn create_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<CreatePlaylistRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let playlist = create_playlist(&state.db, &user.as_actor(), &body.name).await?;
    Ok(Json(serde_json::to_value(playlist)?))
}

/// `GET /api/v1/playlists/{id}` — one playlist with its files, in
/// playlist order.
async fn get_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let playlist = get_playlist(&state.db, &user.as_actor(), &id).await?;
    Ok(Json(serde_json::to_value(playlist)?))
}

/// `DELETE /api/v1/playlists/{id}` — delete a playlist and return it
/// (the deleted row, for the client's confirmation).
async fn delete_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let playlist = get_playlist(&state.db, &user.as_actor(), &id).await?;
    delete_playlist(&state.db, &user.as_actor(), &id).await?;
    Ok(Json(serde_json::to_value(playlist)?))
}

/// Body for `POST /api/v1/playlists/{id}/files`.
#[derive(Debug, Deserialize)]
struct AddFileRequest {
    file_id: String,
}

/// `POST /api/v1/playlists/{id}/files` — add a file and return the
/// playlist (with its new file count).
async fn add_file_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
    Json(body): Json<AddFileRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let playlist = add_file_to_playlist(&state.db, &user.as_actor(), &id, &body.file_id).await?;
    Ok(Json(serde_json::to_value(playlist)?))
}

/// `DELETE /api/v1/playlists/{id}/files/{file_id}` — remove a file
/// and return the playlist (with its new file count).
async fn remove_file_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((id, file_id)): Path<(String, String)>,
) -> AppResult<Json<serde_json::Value>> {
    let playlist = remove_file_from_playlist(&state.db, &user.as_actor(), &id, &file_id).await?;
    Ok(Json(serde_json::to_value(playlist)?))
}
