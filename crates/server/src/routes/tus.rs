//! tus 1.0.0 HTTP routes (doc 02 FR-F2; doc 03 §5).
//!
//! - `OPTIONS /v1/uploads` and `OPTIONS /v1/uploads/{id}` — advertise
//!   version, extensions, max size, checksum algorithms
//! - `POST /v1/uploads` — creation (+ creation-with-upload when the
//!   body is `application/offset+octet-stream`)
//! - `HEAD /v1/uploads/{id}` — resume offset
//! - `PATCH /v1/uploads/{id}` — append a chunk
//! - `DELETE /v1/uploads/{id}` — terminate
//! - `GET /v1/uploads/{id}` — status as JSON (not a tus operation;
//!   the SDK/frontend poll it until `file_id` appears)
//!
//! Authentication (FR-E4): a minted upload JWT (`Authorization:
//! Bearer <token>`, `kind = "upload"`) is accepted on every tus
//! route — it is the SDK/embedder credential — as is the middleware's
//! `CurrentUser` (session, API JWT, or API key — the web UI path).
//! The token binds the upload to one folder; see
//! [`resolve_tus_caller`]. The destination folder resolves as
//! `?folder_id=` → `parent_id` Upload-Metadata key → the token's
//! folder binding → root.
//!
//! Every non-OPTIONS request requires `Tus-Resumable: 1.0.0`, else 412
//! with `Tus-Version`. Handlers are thin adapters over
//! `open_drive_core::services::tus`; the protocol rules live there.
//! Error mapping: `validation_failed("tus.upload_expired")` → 410 Gone,
//! `validation_failed("tus.checksum_mismatch")` → 460 Checksum Mismatch
//! (tus checksum extension), `offset_mismatch` → 409 (foundation
//! `AppError` already maps it).

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, OriginalUri, Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, LOCATION};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::json;
use tokio_util::io::StreamReader;

use crate::state::AppState;
use open_drive_core::config::MILLIS_PER_SECOND;
use open_drive_core::error::{AppError, AppResult};
use open_drive_core::services::auth_service::AuthService;
use open_drive_core::services::{Actor, tus::TusMetadata};

use open_drive_core::services::tus::{
    AppendChunkParams, TUS_CHECKSUM_ALGORITHM, TUS_EXTENSIONS, TUS_VERSION, append_chunk,
    create_upload, expire_uploads, format_http_date, get_upload, parse_upload_checksum,
    require_tus_resumable, terminate_upload,
};

use super::auth::{CurrentUser, request_meta};
use super::auth_api::BEARER_SCHEME_PREFIX;
use crate::routes::rate_limit::{check_upload_create, rate_limited_response};

/// tus checksum-extension status for a chunk checksum mismatch (460).
/// Not a standard HTTP status; the tus checksum extension defines it.
const TUS_CHECKSUM_MISMATCH_STATUS: u16 = 460;

/// A resolved tus caller: the actor, plus the folder a minted upload
/// JWT binds the caller to (FR-E4), if the caller authenticated with
/// one.
struct TusCaller {
    actor: Actor,
    /// The folder id a minted upload JWT binds this caller to, if any.
    upload_folder_id: Option<String>,
}

/// Resolve the tus caller from the request: a minted upload JWT
/// (Bearer, `kind = "upload"`) first — the SDK/embedder credential
/// (FR-E4, AC25/AC26) — then the middleware's `CurrentUser` (session,
/// API JWT, or API key — the web UI path). The middleware never
/// rejects, so an upload-JWT-only request arrives here with no
/// `CurrentUser`; without this branch the whole SDK flow 401s on its
/// first call, because `verify_api_jwt` deliberately rejects
/// `kind = "upload"` tokens. A token whose operations do not include
/// `upload` is rejected (a minted token always carries it; the check
/// is defence in depth). The returned actor is the token's subject,
/// so the service layer's owner checks (`get_upload`, `append_chunk`)
/// apply to upload-JWT callers exactly as to session callers.
async fn resolve_tus_caller(
    state: &AppState,
    headers: &HeaderMap,
    user: Option<CurrentUser>,
) -> AppResult<TusCaller> {
    if let Some(raw) = bearer_token(headers) {
        let auth = AuthService::new(
            state.db.clone(),
            state.config.clone(),
            state.auth_rate_limiter.clone(),
        );
        if let Ok(claims) = auth.verify_upload_token(&raw) {
            if claims
                .operations
                .iter()
                .any(|operation| operation == "upload")
            {
                return Ok(TusCaller {
                    actor: Actor::new(&claims.sub, false),
                    upload_folder_id: Some(claims.folder_id),
                });
            }
            return Err(AppError::Forbidden);
        }
    }
    match user {
        Some(user) => Ok(TusCaller {
            actor: user.as_actor(),
            upload_folder_id: None,
        }),
        None => Err(AppError::Unauthorized),
    }
}

/// The Bearer <redacted> from `Authorization`, if present (same scheme as
/// `routes::auth_api`'s helper, which is private to that module).
fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix(BEARER_SCHEME_PREFIX)
        .filter(|token| !token.is_empty())
        .map(ToString::to_string)
}

/// Build the tus router. The PATCH/POST bodies are raw upload bytes of
/// unbounded framework size: the framework limit is disabled on those
/// routes and the protocol enforces the declared length instead (413
/// past it). All other routes keep the default body limit.
pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/uploads", post(create_handler).options(options_handler))
        .route(
            "/uploads/{id}",
            get(get_upload_handler)
                .head(head_handler)
                .patch(patch_handler)
                .delete(delete_handler)
                .options(options_handler),
        )
        .route_layer(DefaultBodyLimit::disable())
}

/// `Tus-Resumable` response header, present on every non-OPTIONS
/// response (tus core protocol).
fn tus_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    set_header(&mut headers, "tus-resumable", TUS_VERSION);
    headers
}

/// Set a header, ignoring values that cannot parse (all values here are
/// server-generated and ASCII).
fn set_header(headers: &mut HeaderMap, name: &str, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value)
        && let Ok(name) = axum::http::header::HeaderName::from_bytes(name.as_bytes())
    {
        headers.insert(name, value);
    }
}

/// Render an [`AppError`] as the standard error body, with the tus
/// headers attached. `tus.upload_expired` → 410, `tus.checksum_mismatch`
/// → 460 (tus checksum extension); everything else uses the error's own
/// status.
fn tus_error_response(err: AppError) -> Response {
    let (status, code) = match &err {
        AppError::ValidationFailed { detail } if *detail == "tus.upload_expired" => {
            (StatusCode::GONE, "tus.upload_expired")
        }
        AppError::ValidationFailed { detail } if *detail == "tus.checksum_mismatch" => (
            StatusCode::from_u16(TUS_CHECKSUM_MISMATCH_STATUS).unwrap_or(StatusCode::CONFLICT),
            "tus.checksum_mismatch",
        ),
        other => (other.status_code(), other.code()),
    };
    let mut headers = tus_headers();
    set_header(&mut headers, "tus-version", TUS_VERSION);
    (
        status,
        headers,
        Json(json!({ "code": code, "message": code })),
    )
        .into_response()
}

/// 412 for a missing or wrong `Tus-Resumable` header (tus core).
fn precondition_failed() -> Response {
    let mut headers = HeaderMap::new();
    set_header(&mut headers, "tus-version", TUS_VERSION);
    (
        StatusCode::PRECONDITION_FAILED,
        headers,
        Json(json!({ "code": "tus.unsupported_version", "message": "tus.unsupported_version" })),
    )
        .into_response()
}

/// OPTIONS: advertise the protocol (tus core + expiration + checksum).
/// No `Tus-Resumable` is required on OPTIONS.
async fn options_handler(State(state): State<AppState>) -> Response {
    let mut headers = HeaderMap::new();
    set_header(&mut headers, "tus-version", TUS_VERSION);
    set_header(&mut headers, "tus-extension", TUS_EXTENSIONS);
    set_header(
        &mut headers,
        "tus-max-size",
        &state.config.tus_max_upload_bytes.to_string(),
    );
    set_header(
        &mut headers,
        "tus-checksum-algorithm",
        TUS_CHECKSUM_ALGORITHM,
    );
    (StatusCode::NO_CONTENT, headers, Body::empty()).into_response()
}

/// Creation query: the target folder (`?folder_id=...`).
#[derive(Debug, Deserialize)]
pub struct CreateQuery {
    pub folder_id: Option<String>,
}

/// POST creation (tus creation extension; creation-with-upload when the
/// request carries `application/offset+octet-stream` + `Upload-Offset:
/// 0`). Idempotency-Key replays an earlier creation (FR-E2). Returns
/// 201 + `Location` (absolute, built from the configured public URL).
async fn create_handler(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    headers: HeaderMap,
    Query(query): Query<CreateQuery>,
    OriginalUri(original_uri): OriginalUri,
    request: Request,
) -> Response {
    if require_tus_resumable(header_str(&headers, "tus-resumable")).is_err() {
        return precondition_failed();
    }
    let caller = match resolve_tus_caller(&state, &headers, user).await {
        Ok(caller) => caller,
        Err(err) => return tus_error_response(err),
    };
    // Upload-create rate limit (Phase 1, item 1.10: 60/hour per user).
    // Checked after the caller resolves so the key is the user id
    // whatever credential minted the upload — session, API JWT, API
    // key, or a minted upload JWT. A limited creation is 429 with
    // `Retry-After` (and the tus headers, like every tus response).
    if let Some(retry_after) = check_upload_create(&state, &caller.actor.user_id) {
        let mut response = rate_limited_response(retry_after);
        set_header(response.headers_mut(), "tus-resumable", TUS_VERSION);
        set_header(response.headers_mut(), "tus-version", TUS_VERSION);
        return response;
    }
    // An upload JWT binds the upload to one folder (FR-E4): a
    // `?folder_id=` that disagrees with the binding is rejected; with
    // no query parameter the binding is the folder. Without a token
    // the query parameter (or the `parent_id` metadata key, resolved
    // inside `create_upload`) decides.
    let folder_id = match (query.folder_id, &caller.upload_folder_id) {
        (Some(requested), Some(bound)) if requested != *bound => {
            return tus_error_response(AppError::Forbidden);
        }
        (requested, bound) => requested.or_else(|| bound.clone()),
    };
    let result = create_inner(
        &state,
        &caller,
        &headers,
        folder_id,
        original_uri.path().to_string(),
        request,
    )
    .await;
    match result {
        Ok(response) => response,
        Err(err) => tus_error_response(err),
    }
}

async fn create_inner(
    state: &AppState,
    caller: &TusCaller,
    headers: &HeaderMap,
    folder_id: Option<String>,
    request_path: String,
    request: Request,
) -> AppResult<Response> {
    let upload_length: u64 = header_str(headers, "upload-length")
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| AppError::validation_failed("tus.missing_length"))?;
    if headers.get("upload-defer-length").is_some() {
        // Creation-defer-length is deferred per doc 03 §2.7.
        return Err(AppError::validation_failed("tus.defer_length_unsupported"));
    }
    let metadata = TusMetadata::parse(header_str(headers, "upload-metadata"))?;
    let idempotency_key = header_str(headers, "idempotency-key").map(|value| value.to_string());
    let (session, _is_new) = create_upload(
        &state.db,
        &state.config,
        &caller.actor,
        folder_id,
        upload_length,
        metadata,
        idempotency_key,
    )
    .await?;
    // Creation-with-upload: a body of `application/offset+octet-stream`
    // with `Upload-Offset: 0` carries the first chunk.
    let content_type = header_str(headers, "content-type").unwrap_or("");
    let mut new_offset = session.upload_offset;
    let mut completed_file_id: Option<String> = None;
    if content_type.starts_with("application/offset+octet-stream") {
        let offset: u64 = header_str(headers, "upload-offset")
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| AppError::validation_failed("tus.missing_offset"))?;
        if offset != 0 {
            return Err(AppError::OffsetMismatch);
        }
        let meta = request_meta(headers);
        let checksum = parse_upload_checksum(header_str(headers, "upload-checksum"))?;
        let reader = StreamReader::new(
            request
                .into_body()
                .into_data_stream()
                .map(|result| result.map_err(std::io::Error::other)),
        );
        let outcome = append_chunk(
            &state.db,
            &state.blobs,
            &state.jobs,
            AppendChunkParams {
                actor: &caller.actor,
                meta: &meta,
                upload_id: &session.id,
                expected_offset: 0,
                checksum,
            },
            reader,
        )
        .await?;
        new_offset = i64::try_from(outcome.new_offset).unwrap_or(0);
        completed_file_id = outcome.completed.map(|completed| completed.file_id);
    }
    let mut response_headers = tus_headers();
    // The `Location` is built from the configured public URL, but the
    // API prefix must match the one the client used: a creation under
    // `/api/v1/uploads` must point at `/api/v1/uploads/{id}`, not
    // `/v1/uploads/{id}`. The nested router strips the prefix from
    // the request URI, so the prefix is read from `OriginalUri`
    // (the full pre-nest URI) instead.
    let api_prefix = if request_path.starts_with("/api/v1/") {
        "/api/v1"
    } else {
        "/v1"
    };
    let location = format!(
        "{}{}/uploads/{}",
        state.config.public_url.trim_end_matches('/'),
        api_prefix,
        session.id
    );
    set_header(&mut response_headers, LOCATION.as_str(), &location);
    set_header(
        &mut response_headers,
        "upload-offset",
        &new_offset.to_string(),
    );
    set_header(
        &mut response_headers,
        "upload-expires",
        &format_http_date(session.expires_at),
    );
    if let Some(file_id) = completed_file_id {
        set_header(&mut response_headers, "x-file-id", &file_id);
    }
    Ok((StatusCode::CREATED, response_headers, Body::empty()).into_response())
}

/// GET: upload status as JSON (`{id, status, file_id, upload_length,
/// upload_offset}`), for the frontend's completion poll — after the
/// final chunk the tus response carries no body, so the client polls
/// this endpoint until `file_id` appears. `file_id` is `null` until the
/// upload completes. This is a plain JSON status endpoint, not a tus
/// protocol operation, so no `Tus-Resumable` header is required.
async fn get_upload_handler(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let caller = resolve_tus_caller(&state, &headers, user).await?;
    let session = get_upload(&state.db, &caller.actor, &id).await?;
    Ok(Json(json!({
        "id": session.id,
        "status": session.status,
        "file_id": session.file_id,
        "upload_length": session.upload_length,
        "upload_offset": session.upload_offset,
    })))
}

/// HEAD: the resume offset (tus core). `Cache-Control: no-store` so no
/// intermediary serves a stale offset.
async fn head_handler(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if require_tus_resumable(header_str(&headers, "tus-resumable")).is_err() {
        return precondition_failed();
    }
    let caller = match resolve_tus_caller(&state, &headers, user).await {
        Ok(caller) => caller,
        Err(err) => return tus_error_response(err),
    };
    match get_upload(&state.db, &caller.actor, &id).await {
        Ok(session) => {
            let mut response_headers = tus_headers();
            set_header(
                &mut response_headers,
                "upload-offset",
                &session.upload_offset.to_string(),
            );
            set_header(
                &mut response_headers,
                "upload-length",
                &session.upload_length.to_string(),
            );
            set_header(
                &mut response_headers,
                "upload-expires",
                &format_http_date(session.expires_at),
            );
            if let Ok(metadata) = session.parsed_metadata() {
                let header = metadata.to_header();
                if !header.is_empty() {
                    set_header(&mut response_headers, "upload-metadata", &header);
                }
            }
            set_header(&mut response_headers, "cache-control", "no-store");
            (StatusCode::OK, response_headers, Body::empty()).into_response()
        }
        Err(err) => tus_error_response(err),
    }
}

/// PATCH: append a chunk (tus core + checksum extension). The body is
/// streamed straight to the staging file; `Content-Type` must be
/// `application/offset+octet-stream` (415 otherwise). Returns 204 +
/// the new `Upload-Offset`; when the upload completes, `X-File-Id`
/// carries the promoted file's id.
async fn patch_handler(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    if require_tus_resumable(header_str(&headers, "tus-resumable")).is_err() {
        return precondition_failed();
    }
    let caller = match resolve_tus_caller(&state, &headers, user).await {
        Ok(caller) => caller,
        Err(err) => return tus_error_response(err),
    };
    let content_type = header_str(&headers, "content-type").unwrap_or("");
    if !content_type.starts_with("application/offset+octet-stream") {
        let mut response_headers = tus_headers();
        set_header(&mut response_headers, "tus-version", TUS_VERSION);
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            response_headers,
            Json(json!({ "code": "tus.invalid_content_type", "message": "tus.invalid_content_type" })),
        )
            .into_response();
    }
    let offset: u64 =
        match header_str(&headers, "upload-offset").and_then(|value| value.parse().ok()) {
            Some(offset) => offset,
            None => return tus_error_response(AppError::validation_failed("tus.missing_offset")),
        };
    let checksum = match parse_upload_checksum(header_str(&headers, "upload-checksum")) {
        Ok(checksum) => checksum,
        Err(err) => return tus_error_response(err),
    };
    let meta = request_meta(&headers);
    let reader = StreamReader::new(
        request
            .into_body()
            .into_data_stream()
            .map(|result| result.map_err(std::io::Error::other)),
    );
    match append_chunk(
        &state.db,
        &state.blobs,
        &state.jobs,
        AppendChunkParams {
            actor: &caller.actor,
            meta: &meta,
            upload_id: &id,
            expected_offset: offset,
            checksum,
        },
        reader,
    )
    .await
    {
        Ok(outcome) => {
            let mut response_headers = tus_headers();
            set_header(
                &mut response_headers,
                "upload-offset",
                &outcome.new_offset.to_string(),
            );
            // Refresh the expiry for the response (the session row is
            // the source of truth; a read failure falls back to the
            // configured window from now).
            let expires_at = get_upload(&state.db, &caller.actor, &id)
                .await
                .map(|session| session.expires_at)
                .unwrap_or_else(|_| {
                    open_drive_core::db::now_epoch_ms()
                        + (state.config.tus_upload_expiry_secs as i64) * MILLIS_PER_SECOND
                });
            set_header(
                &mut response_headers,
                "upload-expires",
                &format_http_date(expires_at),
            );
            if let Some(completed) = outcome.completed {
                set_header(&mut response_headers, "x-file-id", &completed.file_id);
            }
            (StatusCode::NO_CONTENT, response_headers, Body::empty()).into_response()
        }
        Err(err) => tus_error_response(err),
    }
}

/// DELETE: terminate the upload (tus termination extension).
async fn delete_handler(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if require_tus_resumable(header_str(&headers, "tus-resumable")).is_err() {
        return precondition_failed();
    }
    let caller = match resolve_tus_caller(&state, &headers, user).await {
        Ok(caller) => caller,
        Err(err) => return tus_error_response(err),
    };
    match terminate_upload(&state.db, &caller.actor, &id).await {
        Ok(()) => (StatusCode::NO_CONTENT, tus_headers(), Body::empty()).into_response(),
        Err(err) => tus_error_response(err),
    }
}

/// Read one header value as `&str`, if present and valid.
fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

/// Re-exported for the coordinator: the expiry sweep the job worker
/// (Stream 6) calls on a schedule. `now_ms` is server time in epoch ms.
pub async fn sweep_expired(state: &AppState, now_ms: i64) -> AppResult<u64> {
    expire_uploads(&state.db, now_ms).await
}
