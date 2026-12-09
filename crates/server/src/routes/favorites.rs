//! REST endpoints for the user-scoped Favorites view.

use axum::extract::{Path, Query, State};
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::Deserialize;

use open_drive_core::error::AppResult;
use open_drive_core::services::favorites::{add_favorite, list_favorites, remove_favorite};
use open_drive_core::types::PageParams;

use super::auth::CurrentUser;
use crate::state::AppState;

pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/favorites", get(list_handler))
        .route(
            "/v1/files/{id}/favorite",
            put(add_handler).delete(remove_handler),
        )
}

#[derive(Debug, Deserialize)]
struct FavoriteQuery {
    page_size: Option<u32>,
    page_token: Option<String>,
}

async fn list_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<FavoriteQuery>,
) -> AppResult<Json<serde_json::Value>> {
    let page = list_favorites(
        &state.db,
        &user.as_actor(),
        &PageParams {
            page_size: query.page_size,
            page_token: query.page_token,
        },
    )
    .await?;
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
