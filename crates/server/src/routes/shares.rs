//! Share-link routes (doc 02 FR-S1–S6, FR-E1, FR-E6; doc 03 §5).
//!
//! - `POST /api/v1/shares` — create a link (authenticated, creator owns
//!   the target or is an admin).
//! - `GET /api/v1/shares/{token}` — public metadata for a link.
//! - `POST /api/v1/shares/{token}/unlock` — password check, mints a
//!   short-lived share session; the response is the public metadata
//!   with the minted `session_token` attached.
//! - `PATCH /api/v1/shares/{token}` — change label / visibility / expiry /
//!   download limit (creator or admin; a `hide_download` flip emits
//!   `share.visibility_changed` with old→new values). The segment is
//!   spelled `{token}` (not `{id}`) even though the value is the share
//!   id: axum/matchit requires identical parameter names for the same
//!   path shape, and `GET /api/v1/shares/{token}` already owns that shape.
//! - `DELETE /api/v1/shares/{token}` — instant revoke (creator or admin);
//!   same shared segment name, same reason as `PATCH` above.
//! - `GET /api/v1/files/{id}/shares` — the caller's own links on a file.
//! - `POST /api/v1/nodes/{id}/shares` — create a recipient grant on a
//!   file or folder (FL-20 "final look"; owner only). Recipient
//!   identity is a user id, never an email.
//! - `GET /api/v1/nodes/{id}/shares` — the grants on one node (owner
//!   only), so the owner can discover grant ids to change or revoke.
//! - `GET /api/v1/shared-with-me` — nodes shared with the caller
//!   (FL-20), cursor-paginated, same envelope as the other lists.
//! - `PATCH / DELETE /api/v1/shares/{token}` — when the id is a grant
//!   id, these update / revoke the grant instead of a link (FL-20):
//!   the handler dispatches on the grants table first (a link-share
//!   id passed to a grant path is 404 in the grants table and vice
//!   versa; both ids are UUIDs, so a collision is negligible and the
//!   grant-first order is documented, never silent).
//! - `POST /api/v1/shares/{token}/upload` — file-drop upload into an
//!   `uploader` link (no auth; the link itself authorises).
//! - `GET /s/{token}/preview` — preview-embed JSON for the frontend
//!   `/s/{token}` route (FR-S4): share metadata + exactly what the
//!   link's role permits. This route lives OUTSIDE `/api/v1` — the
//!   coordinator merges this router at the top level, not inside the
//!   `/api/v1` nest (see the app snippet).
//! - `GET /s/{token}/content` — download one file through a link
//!   (`?file_id=...`, session via `X-Share-Session` header or
//!   `?session=`); the share's `download_count` is the audit trail,
//!   so no `file.downloaded` event is recorded for anonymous share
//!   downloads.
//!
//! Password-protected links require the `X-Share-Session` header
//! (from a successful unlock) on the preview endpoint. The session
//! token is never accepted in a query string (it would land in logs).
//! The content endpoint is the exception: it also accepts `?session=`
//! because a plain `<a href>` / `<img src>` download cannot set a
//! header — the token there is a short-lived session token, not the
//! share token itself.

use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::state::AppState;
use open_drive_core::config::MULTIPART_FORM_OVERHEAD_BYTES;
use open_drive_core::db::now_epoch_ms;
use open_drive_core::error::{AppError, AppResult};
use open_drive_core::services::Actor;
use open_drive_core::services::files::{ensure_root_folder, load_download};
use open_drive_core::services::grants::{
    CreateGrantRequest, UpdateGrantRequest, create_grant, grant_exists, list_grants_for_node,
    list_shared_with_me, revoke_grant, update_grant,
};
use open_drive_core::services::shares::{
    CreateShareRequest, ShareRole, UpdateShareRequest, check_download_allowed, create_share,
    find_share_by_token, increment_download_count_tx, list_shares_for_file, preview_content,
    public_metadata, revoke_share, unlock_share, update_share, validate_share_session,
};
use open_drive_core::types::{PageParams, SortOrder};

use super::auth::{CurrentUser, request_meta};
use super::files::{
    FALLBACK_CONTENT_TYPE, deserialize_bool_flag, serve_download, upload_multipart_as,
};

/// Build the shares router. Takes the shared state for the
/// `Router<AppState>` type; handlers read state from the extractor.
/// The file-drop upload route carries the same multipart body limit as
/// `POST /api/v1/files`. Paths are relative: the router is mounted under
/// `/api/v1` by `app::build_router`.
pub fn routes(state: AppState) -> Router<AppState> {
    let multipart_limit = usize::try_from(state.config.small_upload_max_bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(MULTIPART_FORM_OVERHEAD_BYTES);
    Router::new()
        .route("/shares", post(create_share_handler))
        .route("/shares/{token}", get(public_metadata_handler))
        .route("/shares/{token}/unlock", post(unlock_share_handler))
        .route(
            "/shares/{token}/upload",
            post(share_upload_handler).layer(DefaultBodyLimit::max(multipart_limit)),
        )
        .route(
            // Same `{token}` segment name as the GET route above:
            // axum/matchit rejects two routes of the same shape with
            // different parameter names (`{id}` vs `{token}`). The
            // handlers read the segment positionally as the share id.
            "/shares/{token}",
            patch(update_share_handler).delete(revoke_share_handler),
        )
        .route("/files/{id}/shares", get(list_file_shares_handler))
        .route("/shared-with-me", get(list_shared_with_me_handler))
        .route(
            "/nodes/{id}/shares",
            post(create_grant_handler).get(list_node_grants_handler),
        )
}

/// Public share-embed routes. These live at the top level (`/s/...`),
/// outside the API prefix, so they are registered separately by
/// `app::build_router` and never nested under `/api/v1`.
pub fn public_routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/s/{token}/preview", get(preview_handler))
        .route("/s/{token}/content", get(share_content_handler))
}

async fn create_share_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Json(req): Json<CreateShareRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let created = create_share(&state.db, &state.config, &user.as_actor(), &req, &meta).await?;
    Ok(Json(serde_json::to_value(created)?))
}

async fn public_metadata_handler(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let view = public_metadata(&state.db, &token).await?;
    Ok(Json(serde_json::to_value(view)?))
}

/// Unlock body: the plaintext password, when the link has one.
/// Never logged, never stored.
#[derive(Debug, Deserialize)]
pub struct UnlockRequest {
    pub password: Option<String>,
}

async fn unlock_share_handler(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    Json(req): Json<UnlockRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let session = unlock_share(
        &state.db,
        &state.config,
        &token,
        req.password.as_deref(),
        &meta,
    )
    .await?;
    // The unlock response is the public metadata with the minted
    // session attached: `session_token` (64 hex chars) and `expires_at`
    // (the link expiry, still in the future for a usable link) — the
    // shape the Stream 5 test and the frontend `ShareInfo` expect.
    let mut view = public_metadata(&state.db, &token).await?;
    view.session_token = Some(session.session_token);
    Ok(Json(serde_json::to_value(view)?))
}

async fn update_share_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(share_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    // FL-20 dispatch: a grant id updates the grant (role change);
    // a link-share id updates the link. The two updates take
    // different bodies, so the JSON is parsed per branch. Grant ids
    // and link-share ids are both UUIDs; a link id is 404 in the
    // grants table, so the grant-first lookup can never misroute a
    // link.
    if grant_exists(&state.db, &share_id).await? {
        let grant_req: UpdateGrantRequest = serde_json::from_value(body)
            .map_err(|_| AppError::validation_failed("share.invalid_update"))?;
        let updated =
            update_grant(&state.db, &user.as_actor(), &meta, &share_id, &grant_req).await?;
        return Ok(Json(serde_json::to_value(updated)?));
    }
    let req: UpdateShareRequest = serde_json::from_value(body)
        .map_err(|_| AppError::validation_failed("share.invalid_update"))?;
    let updated = update_share(
        &state.db,
        &state.config,
        &user.as_actor(),
        &share_id,
        &req,
        &meta,
    )
    .await?;
    Ok(Json(serde_json::to_value(updated)?))
}

async fn revoke_share_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(share_id): Path<String>,
    headers: HeaderMap,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    // FL-20 dispatch, same rule as the PATCH handler: a grant id
    // revokes the grant (no notification on revoke); a link-share
    // id revokes the link.
    if grant_exists(&state.db, &share_id).await? {
        let revoked = revoke_grant(&state.db, &user.as_actor(), &meta, &share_id).await?;
        return Ok(Json(serde_json::to_value(revoked)?));
    }
    let revoked = revoke_share(&state.db, &user.as_actor(), &share_id, &meta).await?;
    Ok(Json(serde_json::to_value(revoked)?))
}

/// `POST /api/v1/nodes/{id}/shares` — create a recipient grant on a
/// file or folder (FL-20; owner or admin only). Re-granting the same
/// node to the same user updates the role (upsert). Emits
/// `share.permission_granted` and a `share.granted` notification to
/// the grantee. The response is the grant.
async fn create_grant_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(node_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<CreateGrantRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let created = create_grant(&state.db, &user.as_actor(), &meta, &node_id, &req).await?;
    Ok(Json(serde_json::to_value(created)?))
}

/// `GET /api/v1/nodes/{id}/shares` — the grants on one node (FL-20;
/// owner or admin only). No cursor: a node's grant list is short.
async fn list_node_grants_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(node_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let items = list_grants_for_node(&state.db, &user.as_actor(), &node_id).await?;
    Ok(Json(json!({ "items": items, "next_page_token": null })))
}

/// `GET /api/v1/shared-with-me` — nodes shared with the caller
/// (FL-20), cursor-paginated, same envelope as the other lists.
/// `order` is `asc` / `desc` (default `desc`, newest grants first).
async fn list_shared_with_me_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(page): Query<PageParams>,
    Query(order_query): Query<SharedWithMeQuery>,
) -> AppResult<Json<serde_json::Value>> {
    let order = match order_query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let page_result = list_shared_with_me(
        &state.db,
        &user.as_actor(),
        page.page_size(),
        order,
        page.cursor()?,
    )
    .await?;
    Ok(Json(json!({
        "items": page_result.items,
        "next_page_token": page_result.next_page_token,
    })))
}

#[derive(Debug, Deserialize)]
pub struct SharedWithMeQuery {
    pub order: Option<String>,
}

async fn preview_handler(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> AppResult<(HeaderMap, Json<serde_json::Value>)> {
    let session_token = headers
        .get("x-share-session")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let preview = preview_content(&state.db, &token, session_token.as_deref()).await?;
    // The app-wide security-headers middleware skips `/s/` paths, so
    // the preview sets its own CSP: the embed is a read-only
    // bearer-token view meant to be framed by whoever holds the link
    // (see `sdk/README.md` § "Embed security model").
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        axum::http::HeaderValue::from_static("frame-ancestors *"),
    );
    Ok((response_headers, Json(serde_json::to_value(preview)?)))
}

/// `GET /api/v1/files/{id}/shares` — the caller's own links on a file
/// (owner only). No cursor: a file's link list is short. `sort` must
/// be `created_at` (the only key) when given; `order` is `asc` /
/// `desc` (default).
#[derive(Debug, Deserialize)]
pub struct FileSharesQuery {
    pub sort: Option<String>,
    pub order: Option<String>,
}

async fn list_file_shares_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(file_id): Path<String>,
    Query(query): Query<FileSharesQuery>,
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
    let items = list_shares_for_file(&state.db, &user.as_actor(), &file_id, order).await?;
    Ok(Json(json!({ "items": items, "next_page_token": null })))
}

/// Query for the file-drop upload: an optional share session, for
/// password-protected links (the `X-Share-Session` header wins when
/// both are present).
#[derive(Debug, Deserialize)]
pub struct ShareUploadQuery {
    pub session: Option<String>,
}

/// Read a share session token from the header, falling back to the
/// `?session=` query parameter.
fn share_session_token(headers: &HeaderMap, query_session: Option<&str>) -> Option<String> {
    headers
        .get("x-share-session")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| query_session.map(str::to_string))
}

/// Require a valid session for `share` (password-protected links
/// only): the session must exist, be unexpired, and belong to this
/// share. A missing or invalid session is 401.
async fn require_share_session(
    state: &AppState,
    share_id: &str,
    session_token: Option<String>,
) -> AppResult<()> {
    let Some(session_token) = session_token else {
        return Err(AppError::Unauthorized);
    };
    match validate_share_session(&state.db, &session_token).await? {
        Some(session) if session.share_id == share_id => Ok(()),
        _ => Err(AppError::Unauthorized),
    }
}

/// `POST /api/v1/shares/{token}/upload` — file-drop upload into an
/// `uploader` link (FR-S1). No authentication: the link itself
/// authorises. The file lands in the share's folder (for a file share,
/// the shared file's folder; the owner's root when that file has no
/// folder), uploaded as the share owner. Returns the created file
/// (201), like `POST /api/v1/files`.
async fn share_upload_handler(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<ShareUploadQuery>,
    headers: HeaderMap,
    request: Request,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let share = find_share_by_token(&state.db, &token)
        .await?
        .ok_or(AppError::NotFound)?;
    if !share.is_usable(now_epoch_ms()) {
        return Err(AppError::NotFound);
    }
    if share.role != ShareRole::Uploader {
        return Err(AppError::Forbidden);
    }
    if share.has_password {
        require_share_session(
            &state,
            &share.id,
            share_session_token(&headers, query.session.as_deref()),
        )
        .await?;
    }
    let actor = Actor::new(&share.created_by, false);
    let parent_id = match &share.folder_id {
        Some(folder_id) => folder_id.clone(),
        None => {
            let file_id = share.file_id.clone().ok_or(AppError::NotFound)?;
            let folder: Option<String> =
                sqlx::query_scalar("SELECT folder_id FROM files WHERE id = ?")
                    .bind(&file_id)
                    .fetch_optional(state.db.pool())
                    .await?;
            match folder {
                Some(folder_id) => folder_id,
                None => ensure_root_folder(&state.db, &share.created_by).await?.id,
            }
        }
    };
    let file = upload_multipart_as(&state, &actor, headers, request, Some(&parent_id)).await?;
    Ok((StatusCode::CREATED, Json(serde_json::to_value(file)?)))
}

/// Query for the share content endpoint: the file to download
/// (required) plus an optional session, for password-protected links
/// (the `X-Share-Session` header wins when both are present).
/// `?download=1` marks the request as a download (`Content-Disposition:
/// attachment`); without it the response is inline.
#[derive(Debug, Deserialize)]
pub struct ShareContentQuery {
    pub file_id: String,
    pub session: Option<String>,
    #[serde(default, deserialize_with = "deserialize_bool_flag")]
    pub download: Option<bool>,
}

/// `GET /s/{token}/content` — download one file through a link
/// (FR-S1, FR-S4). The file must be the shared file itself, or a direct
/// child of the shared folder. The download count is incremented in its
/// own transaction BEFORE serving (a failed increment fails the
/// request). No `file.downloaded` audit event is recorded for anonymous
/// share downloads — the share's `download_count` is the audit trail.
async fn share_content_handler(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<ShareContentQuery>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let share = find_share_by_token(&state.db, &token)
        .await?
        .ok_or(AppError::NotFound)?;
    let now_ms = now_epoch_ms();
    if !share.is_usable(now_ms) {
        return Err(AppError::NotFound);
    }
    if share.has_password {
        require_share_session(
            &state,
            &share.id,
            share_session_token(&headers, query.session.as_deref()),
        )
        .await?;
    }
    // Resolve the file against the link's target.
    if let Some(shared_file_id) = &share.file_id {
        if shared_file_id != &query.file_id {
            return Err(AppError::NotFound);
        }
    } else if let Some(folder_id) = &share.folder_id {
        let file_folder: Option<String> =
            sqlx::query_scalar("SELECT folder_id FROM files WHERE id = ?")
                .bind(&query.file_id)
                .fetch_optional(state.db.pool())
                .await?;
        if file_folder.as_deref() != Some(folder_id.as_str()) {
            return Err(AppError::NotFound);
        }
    } else {
        return Err(AppError::NotFound);
    }
    check_download_allowed(&share, now_ms)?;
    let mut tx = state.db.pool().begin().await?;
    increment_download_count_tx(&mut tx, &share.id).await?;
    tx.commit().await?;
    let owner = Actor::new(&share.created_by, false);
    let target = load_download(&state.db, &owner, &query.file_id).await?;
    let content_type = target
        .detected_mime
        .clone()
        .unwrap_or_else(|| FALLBACK_CONTENT_TYPE.to_string());
    serve_download(
        &state,
        &target,
        &headers,
        &content_type,
        query.download.unwrap_or(false),
    )
    .await
}
