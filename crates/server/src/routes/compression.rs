//! Compression report endpoint (doc 02 FR-C9; doc 03 §5).
//!
//! `GET /api/v1/files/{id}/compression` returns the latest honest
//! compression report for a file (preset, quality/level actually used,
//! original vs compressed size, mode, metadata-strip / ICC flags, and
//! the structured `details` the UI renders through locale files).
//! No report exists yet while the background job is still queued or
//! running — the UI shows the original size until then (FR-C8).
//!
//! Auth: the handler extracts [`CurrentUser`] (inserted by Stream 2's
//! auth layer in production; the test-only middleware in tests) and
//! requires file access via [`require_file_access`] — owner or admin
//! only. The preset settings themselves live on `PUT /api/v1/settings/compression`
//! (typed settings, Phase 1 item 1.2); this module only reads the resolved
//! values the job handler stored.

use axum::Json;
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Router, http::StatusCode};
use serde_json::json;

use open_drive_core::error::{AppError, AppResult};
use open_drive_core::services::compression::find_report;
use open_drive_core::services::require_file_access;

use super::auth::CurrentUser;
use crate::state::AppState;

/// Build the compression-report router. The `state` parameter is
/// accepted so the merge site is explicit; the parent router in
/// `app.rs` applies the state (axum merges sub-routers before the
/// single top-level `with_state` call).
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new().route("/files/{id}/compression", get(get_compression_report))
}

/// Latest compression report for a file, or 404 when no compression
/// job has finished for it yet (or the file does not exist / is not
/// visible to the caller — both are 404, never a leak).
async fn get_compression_report(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(file_id): Path<String>,
) -> AppResult<impl IntoResponse> {
    require_file_access(&state.db, &user.as_actor(), &file_id).await?;
    let report = find_report(state.db.pool(), &file_id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((StatusCode::OK, Json(json!(report))))
}
