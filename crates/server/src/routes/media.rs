//! Media endpoint: thumbnails (doc 02 FR-D4; doc 03 §5).
//!
//! `GET /api/v1/files/{id}/thumbnail?size=256|512|1280` serves a derived
//! thumbnail PNG. Only the sizes in [`THUMBNAIL_SIZES_PX`] exist; any
//! other `size` is a validation error. Full originals are never served
//! from this route (FR-D4: grids must not serve full originals).
//!
//! Auth: the handler extracts [`CurrentUser`] (inserted by Stream 2's
//! auth layer in production; the test-only middleware in tests) and
//! requires file read access via [`require_file_read_access`] — owner,
//! admin, or grantee (FL-21). Shared-link thumbnail access is Stream 5's decision (share
//! roles decide whether a thumbnail may be served to an anonymous
//! visitor); this route does not implement it.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Router, http::StatusCode};
use serde::Deserialize;

use open_drive_core::config::{THUMBNAIL_GRID_PX, THUMBNAIL_SIZES_PX};
use open_drive_core::error::{AppError, AppResult};
use open_drive_core::services::activity::record_preview_if_configured;
use open_drive_core::services::media::ThumbnailStore;
use open_drive_core::services::{file_snapshot, require_file_read_access};

use super::auth::{CurrentUser, request_meta};
use crate::state::AppState;

/// Query parameters for the thumbnail endpoint.
#[derive(Debug, Deserialize)]
pub struct ThumbnailQuery {
    /// Requested long-edge size in pixels. Defaults to the grid size.
    pub size: Option<u32>,
}

/// Build the media router. The `state` parameter is accepted so the
/// merge site is explicit; the parent router in `app.rs` applies the
/// state (axum merges sub-routers before the single top-level
/// `with_state` call).
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new().route("/files/{id}/thumbnail", get(get_thumbnail))
}

/// Serve one derived thumbnail PNG, or 404 when it was never generated
/// (or the file does not exist / is not visible to the caller).
async fn get_thumbnail(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(file_id): Path<String>,
    Query(query): Query<ThumbnailQuery>,
    headers: HeaderMap,
) -> AppResult<impl IntoResponse> {
    let size_px = query.size.unwrap_or(THUMBNAIL_GRID_PX);
    // The allowlist is the same single list the thumbnails job
    // generates from (FL-07): no second hardcoded size list.
    if !THUMBNAIL_SIZES_PX.contains(&size_px) {
        return Err(AppError::validation_failed("media.invalid_thumbnail_size"));
    }
    // Grantees may view thumbnails of files shared with them (FL-21).
    require_file_read_access(&state.db, &user.as_actor(), &file_id).await?;
    // Best-effort `file.previewed` event (FR-L10): on by default for
    // shared files, off by default for a user's own files — so serving
    // a thumbnail never fails because the log write did. The file name
    // is best-effort too (a lookup failure just logs without a name).
    let file_name = file_snapshot(&state.db, &file_id)
        .await
        .ok()
        .and_then(|(name, _)| name);
    if let Err(err) = record_preview_if_configured(
        &state.db,
        &state.config,
        Some(&user.id),
        &file_id,
        file_name.as_deref(),
        false,
        &request_meta(&headers),
    )
    .await
    {
        tracing::warn!(error = %err, file_id = %file_id, "preview event logging failed");
    }
    let store = ThumbnailStore::from_blob_root(state.blobs.root());
    let bytes = store
        .get(&file_id, size_px)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static("image/png"))],
        bytes,
    ))
}
