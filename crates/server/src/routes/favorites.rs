//! REST endpoints for the user-scoped Favorites view.

use axum::extract::{Path, Query, State};
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::Deserialize;

use open_drive_core::error::AppResult;
use open_drive_core::services::favorites::{
    FavoriteSortKey, add_favorite, add_favorite_folder, list_favorites, remove_favorite,
    remove_favorite_folder,
};
use open_drive_core::types::{PageParams, SortOrder, SortedCursor};

use super::auth::CurrentUser;
use crate::state::AppState;

pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/favorites", get(list_handler))
        .route(
            "/files/{id}/favorite",
            put(add_handler).delete(remove_handler),
        )
        .route(
            "/folders/{id}/favorite",
            put(add_folder_handler).delete(remove_folder_handler),
        )
}

#[derive(Debug, Deserialize)]
struct FavoriteQuery {
    /// Sort key: `favorited_at` (default) / `created_at` / `updated_at` /
    /// `name` / `size`.
    sort: Option<String>,
    /// Sort direction: `asc` / `desc` (default).
    order: Option<String>,
    page_size: Option<u32>,
    page_token: Option<String>,
}

async fn list_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<FavoriteQuery>,
) -> AppResult<Json<serde_json::Value>> {
    let page_size = PageParams {
        page_size: query.page_size,
        page_token: None,
    }
    .page_size();
    let sort = match query.sort.as_deref() {
        Some(value) => FavoriteSortKey::parse(value)?,
        None => FavoriteSortKey::FavoritedAt,
    };
    let order = match query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let cursor = match query.page_token.as_deref() {
        Some(token) => Some(SortedCursor::decode(token)?),
        None => None,
    };
    let page = list_favorites(&state.db, &user.as_actor(), page_size, sort, order, cursor).await?;
    Ok(Json(serde_json::to_value(page)?))
}

async fn add_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(file_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    add_favorite(&state.db, &user.as_actor(), &file_id).await?;
    Ok(Json(
        serde_json::json!({ "file_id": file_id, "is_favorite": true }),
    ))
}

async fn remove_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(file_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    remove_favorite(&state.db, &user.as_actor(), &file_id).await?;
    Ok(Json(
        serde_json::json!({ "file_id": file_id, "is_favorite": false }),
    ))
}

/// `PUT /folders/{id}/favorite` (FL-44): favorite a folder.
async fn add_folder_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(folder_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    add_favorite_folder(&state.db, &user.as_actor(), &folder_id).await?;
    Ok(Json(
        serde_json::json!({ "folder_id": folder_id, "is_favorite": true }),
    ))
}

/// `DELETE /folders/{id}/favorite` (FL-44): unfavorite a folder.
async fn remove_folder_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(folder_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    remove_favorite_folder(&state.db, &user.as_actor(), &folder_id).await?;
    Ok(Json(
        serde_json::json!({ "folder_id": folder_id, "is_favorite": false }),
    ))
}
