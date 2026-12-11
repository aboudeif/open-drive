//! File/folder HTTP routes (doc 03 §5; doc 02 FR-F1–F10, FR-E1–E2).
//!
//! All routes live under `/api/v1` (Phase 1, Batch 6 deleted the
//! legacy `/v1` mount). `routes_api_v1` registers the `/files/{id}/…`
//! sub-resources that keep their path (content, download, versions)
//! plus the multipart upload (`POST /files`); the list / single-item
//! / rename / delete resources live at `/nodes`, folder creation at
//! `/folders`, and trash at `/trash` — those paths are registered by
//! `routes::api_v1`, with the handlers in this module.
//!
//! - `GET /api/v1/nodes` — cursor listing (`parent_id`, `category` filters)
//! - `GET /api/v1/nodes/{id}` — file or folder metadata
//! - `GET /api/v1/files/{id}/content` — streaming download with Range for
//!   files; a ZIP archive of the folder's contents for folders (FR-F10)
//! - `GET /api/v1/files/{id}/download` — same bytes, always `attachment`
//! - `POST /api/v1/files` — small-file multipart upload only
//! - `POST /api/v1/folders` — folder creation
//!   (JSON `{"kind": "folder", ...}`)
//! - `PATCH /api/v1/nodes/{id}` — rename / move (optimistic concurrency)
//! - `DELETE /api/v1/nodes/{id}` — trash
//! - `POST /api/v1/trash/{id}/restore` — restore from trash
//! - `DELETE /api/v1/trash/{id}` — permanent delete after the
//!   retention window
//! - `GET /api/v1/files/{id}/versions` — version list
//! - `POST /api/v1/files/{id}/versions/{version_id}/restore` — restore a
//!   version
//!
//! Handlers are thin adapters over `open_drive_core::services::files`
//! and `versions`. No business rule lives here.

use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, Request, State};
use axum::http::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG,
    IF_RANGE, RANGE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::Stream;
use serde::Deserialize;
use tokio_util::io::ReaderStream;

use crate::state::AppState;
use open_drive_core::BlobStore;
use open_drive_core::config::{
    DOWNLOAD_ZIP_FILENAME, MULTIPART_FORM_OVERHEAD_BYTES, SMALL_UPLOAD_MAX_BYTES,
};
use open_drive_core::error::{AppError, AppResult};
use open_drive_core::services::Actor;
use open_drive_core::services::files::{
    DownloadTarget, FileDto, FolderZipEntry, ListChildrenParams, ListItem, NodeSortKey,
    RangeOutcome, collect_download_zip_entries, collect_folder_zip_entries, create_folder,
    delete_trash_bulk, enrich_file_favorites, enrich_folder_aggregates, enrich_folder_favorites,
    ensure_upload_path_folders, finalize_upload, get_file_any_state_readable, get_file_readable,
    get_folder_any_state_readable, get_folder_readable, get_item, list_all_files, list_children,
    load_download_variant, parse_range, permanently_delete_file, permanently_delete_folder,
    rename_or_move_file, rename_or_move_folder, restore_file, restore_folder, restore_trash_bulk,
    trash_file, trash_folder, write_folder_zip,
};
use open_drive_core::services::media::ThumbnailStore;
use open_drive_core::services::versions::{list_versions, restore_version};
use open_drive_core::types::{Id, PageParams, SortOrder, SortedCursor};

use super::auth::{CurrentUser, request_meta};

/// Content-Type used when no detected MIME is stored yet (Stream 4's
/// classification has not run). Never the extension (FR-F9).
pub(crate) const FALLBACK_CONTENT_TYPE: &str = "application/octet-stream";

/// Content-Type of a folder download: a ZIP archive (FR-F10).
const FOLDER_ZIP_CONTENT_TYPE: &str = "application/zip";

/// Build the `/api/v1` files router (Batch 1.5 renames): only the
/// routes that keep their `/files` path under `/api/v1` — the
/// multipart small-file upload, the content/download sub-resources,
/// and versions. List / single-item / rename / delete live at
/// `/nodes`, folder creation at `/folders`, trash at `/trash` (all
/// registered by `routes::api_v1`); the old `/files` list/item/
/// restore paths do not exist on this mount.
pub fn routes_api_v1(state: AppState) -> Router<AppState> {
    let multipart_limit = usize::try_from(state.config.small_upload_max_bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(MULTIPART_FORM_OVERHEAD_BYTES);
    Router::new()
        .route(
            "/files",
            post(upload_multipart_handler).layer(DefaultBodyLimit::max(multipart_limit)),
        )
        .route("/files/{id}/content", get(download_handler))
        .route("/files/{id}/download", get(download_attachment_handler))
        .route("/files/{id}/versions", get(list_versions_handler))
        .route(
            "/files/{id}/versions/{version_id}/restore",
            post(restore_version_handler),
        )
}

/// List query: folder + category filters plus cursor pagination.
/// `trash=true` lists trashed items instead of live ones.
///
/// The pagination fields are inlined here, deliberately NOT
/// `#[serde(flatten)] PageParams`: `serde_urlencoded` cannot
/// deserialize a flattened struct that contains numeric fields
/// (serde#1183 — buffered values arrive as strings, so `page_size=2`
/// fails to parse as `u32` and axum rejects the request with 400
/// before the handler runs). Inlining keeps every field a direct
/// query-string key, which `serde_urlencoded` parses natively.
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub parent_id: Option<String>,
    pub category: Option<String>,
    /// Content-classification label filter (review-fix item 2).
    pub classification: Option<String>,
    /// Audio genre filter (review-fix item 7e).
    pub genre: Option<String>,
    /// Audio artist filter (review-fix item 7e).
    pub artist: Option<String>,
    /// Audio album filter (review-fix item 7e).
    pub album: Option<String>,
    pub scope: Option<String>,
    pub trash: Option<bool>,
    /// Sort key: `created_at` (default) / `updated_at` / `name` / `size`.
    pub sort: Option<String>,
    /// Sort direction: `asc` / `desc` (default).
    pub order: Option<String>,
    /// Requested page size; defaults and clamps per FR-F8.
    pub page_size: Option<u32>,
    /// Opaque cursor from a previous response's `next_page_token`.
    pub page_token: Option<String>,
}

pub(crate) async fn list_files_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<serde_json::Value>> {
    list_page(&state, &user, &query, query.trash.unwrap_or(false)).await
}

/// `GET /api/v1/trash` — the trashed items under one parent (root
/// when `parent_id` is omitted), same sort / pagination as the node
/// list. The `trash` query flag is ignored here: this route IS the
/// trash view, so `trash=true` is forced. (The `?trash=true` flag form
/// on the removed `/v1/files` list is gone with the `/v1` mount —
/// Phase 1, Batch 6; under `/api/v1/files` it never existed, there is
/// no `GET /api/v1/files`.)
pub(crate) async fn list_trash_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<serde_json::Value>> {
    list_page(&state, &user, &query, true).await
}

/// Shared list implementation for the node list and the trash view;
/// `trash` selects live items (`false`) or trashed ones (`true`).
async fn list_page(
    state: &AppState,
    user: &CurrentUser,
    query: &ListQuery,
    trash: bool,
) -> AppResult<Json<serde_json::Value>> {
    let page_size = PageParams {
        page_size: query.page_size,
        page_token: None,
    }
    .page_size();
    let sort = match query.sort.as_deref() {
        Some(value) => NodeSortKey::parse(value)?,
        None => NodeSortKey::CreatedAt,
    };
    let order = match query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let cursor = match query.page_token.as_deref() {
        Some(token) => Some(SortedCursor::decode(token)?),
        None => None,
    };
    let params = ListChildrenParams {
        parent_id: query.parent_id.as_deref(),
        category: query.category.as_deref(),
        classification: query.classification.as_deref(),
        genre: query.genre.as_deref(),
        artist: query.artist.as_deref(),
        album: query.album.as_deref(),
        trash,
        page_size,
        sort,
        order,
        cursor,
    };
    let page = match query.scope.as_deref() {
        Some("all") if query.parent_id.is_none() => {
            list_all_files(&state.db, &user.as_actor(), params).await?
        }
        None | Some("folder") | Some("all") => {
            list_children(&state.db, &user.as_actor(), params).await?
        }
        Some(_) => return Err(AppError::validation_failed("list.invalid_scope")),
    };
    Ok(Json(serde_json::to_value(page)?))
}

pub(crate) async fn get_item_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let mut item = get_item(&state.db, &user.as_actor(), &id).await?;
    match &mut item {
        ListItem::File(file) => {
            enrich_file_favorites(&state.db, &user.id, std::slice::from_mut(file)).await?;
        }
        ListItem::Folder(folder) => {
            // Aggregates are computed over the folder's owner's rows
            // (FL-21: a grantee viewing a shared folder sees the
            // owner's children).
            let owner_id = folder.owner_id.clone();
            enrich_folder_aggregates(&state.db, &owner_id, std::slice::from_mut(folder), false)
                .await?;
            enrich_folder_favorites(&state.db, &user.id, std::slice::from_mut(folder)).await?;
        }
    }
    Ok(Json(serde_json::to_value(item)?))
}

/// Download query: `?variant=original|compressed` (FR-F7). `original`
/// is the default; `compressed` serves the latest compression report's
/// derived blob when one exists, else the original. `?download=1` marks
/// the request as a download: the response carries
/// `Content-Disposition: attachment`; without it the response is inline
/// (no `Content-Disposition` header), so media preview and playback
/// keep working on the same endpoint. The flag accepts `1`/`true`
/// (and `0`/`false`) because a query string carries no JSON booleans.
#[derive(Debug, Deserialize)]
pub struct DownloadQuery {
    pub variant: Option<String>,
    #[serde(default, deserialize_with = "deserialize_bool_flag")]
    pub download: Option<bool>,
}

/// Deserialize a boolean query flag that accepts `1`/`true` as true
/// and `0`/`false` as false (a query string carries no JSON booleans,
/// so plain `bool` would reject `?download=1`).
pub(crate) fn deserialize_bool_flag<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    match value.as_deref() {
        None => Ok(None),
        Some("1") | Some("true") | Some("TRUE") | Some("True") => Ok(Some(true)),
        Some("0") | Some("false") | Some("FALSE") | Some("False") => Ok(Some(false)),
        Some(other) => Err(serde::de::Error::custom(format!(
            "invalid boolean flag: {other}"
        ))),
    }
}

pub(crate) async fn download_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<DownloadQuery>,
) -> AppResult<Response> {
    download_inner(
        &state,
        &user,
        &id,
        &headers,
        query.variant.as_deref(),
        query.download.unwrap_or(false),
    )
    .await
}

/// `GET /api/v1/files/{id}/download` — thin alias for the content
/// endpoint that always forces `Content-Disposition: attachment`
/// (equivalent to `content?download=1`, spec rows #20/#21). The
/// `?variant=` parameter still applies; a `?download=` flag, if
/// given, is ignored because the answer is always a download.
pub(crate) async fn download_attachment_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<DownloadQuery>,
) -> AppResult<Response> {
    download_inner(&state, &user, &id, &headers, query.variant.as_deref(), true).await
}

/// Shared download implementation for [`download_handler`] and
/// [`download_attachment_handler`]: resolve the variant, record the
/// `file.downloaded` event best-effort, then serve the bytes
/// (or a folder ZIP for folders). `attachment` adds
/// `Content-Disposition: attachment`; without it the response is
/// inline (no `Content-Disposition` header).
async fn download_inner(
    state: &AppState,
    user: &CurrentUser,
    id: &str,
    headers: &HeaderMap,
    variant: Option<&str>,
    attachment: bool,
) -> AppResult<Response> {
    match load_download_variant(&state.db, &user.as_actor(), id, variant).await {
        Ok(target) => {
            let content_type = target
                .detected_mime
                .clone()
                .unwrap_or_else(|| FALLBACK_CONTENT_TYPE.to_string());
            let meta = request_meta(headers);
            // The download itself is the `file.downloaded` event (FR-L2); it is
            // recorded best-effort AFTER the response is built, in its own
            // transaction — a logging failure must never fail a download.
            // (The activity service owns the read side; the write here uses the
            // same audit::record API.)
            let db = state.db.clone();
            let actor = user.as_actor();
            let file_id = target.file_id.clone();
            let file_name = target.name.clone();
            tokio::spawn(async move {
                let mut tx = match db.pool().begin().await {
                    Ok(tx) => tx,
                    Err(_) => return,
                };
                let mut event = open_drive_core::audit::ActivityEvent::file_action(
                    &actor.user_id,
                    "file.downloaded",
                    &file_id,
                    &file_name,
                );
                event.actor_ip = meta.actor_ip.clone();
                event.user_agent = meta.user_agent.clone();
                event.correlation_id = meta.correlation_id.clone();
                if open_drive_core::audit::record(&mut tx, &event)
                    .await
                    .is_ok()
                {
                    let _ = tx.commit().await;
                }
            });
            serve_download(state, &target, headers, &content_type, attachment).await
        }
        // Not a downloadable file: it may be a folder, whose download
        // is a ZIP archive (FR-F10) — or nothing at all. A folder used
        // to fall through here as a JSON 404, which a browser following
        // a `download` link saved as a `.json` file (2026-12-09). Any
        // other error propagates unchanged.
        Err(AppError::NotFound) => serve_folder_zip(state, user, id, headers).await,
        Err(err) => Err(err),
    }
}

/// Serve a folder download as a ZIP archive (FR-F10), via the shared
/// [`build_and_stream_zip`] helper. `?variant=` is ignored for folders
/// (a ZIP always holds current originals, FR-F7). `Range` is ignored: a
/// ZIP has no stable byte ranges across builds, so folders always get a
/// full 200 with a `Content-Length`. An unknown id, another owner's
/// folder, or a trashed folder is 404 — the same answer a missing file
/// gets, so no existence oracle leaks. A grantee may download a folder
/// shared with them (FL-21).
async fn serve_folder_zip(
    state: &AppState,
    user: &CurrentUser,
    folder_id: &str,
    headers: &HeaderMap,
) -> AppResult<Response> {
    let actor = user.as_actor();
    let (folder_name, entries) = collect_folder_zip_entries(&state.db, &actor, folder_id).await?;
    let mut event = open_drive_core::audit::ActivityEvent::file_action(
        &actor.user_id,
        "system.bulk_download",
        folder_id,
        &folder_name,
    );
    event.target_type = Some("folder".to_string());
    event.target_id = Some(folder_id.to_string());
    event.file_id = None;
    build_and_stream_zip(
        state,
        headers,
        entries,
        &format!("{folder_name}.zip"),
        event,
    )
    .await
}

/// Build a ZIP archive from `entries` and stream it as an attachment
/// (FL-26 "final look": shared by the folder ZIP and the multi-node
/// ZIP download).
///
/// The archive is built to a temp file under the staging directory in
/// `spawn_blocking` (constant memory, NFR-P2 — see
/// [`write_folder_zip`]), then streamed to the client; the temp file
/// is deleted when the stream ends or is dropped ([`ZipFileStream`]).
/// `Range` is ignored: a ZIP has no stable byte ranges across builds,
/// so the response is always a full 200 with a `Content-Length`.
/// `Content-Disposition` is `attachment` with `archive_name`.
///
/// The download itself is the `system.bulk_download` event (FR-L2
/// catalogue: bulk download is a system event, not a per-file one);
/// `event` arrives pre-built by the caller (it names the download);
/// the helper fills in `details` (entry count + total bytes only,
/// FR-L8: no file contents, only names/IDs and metadata) and records
/// it best-effort, in its own transaction, like the file download —
/// a logging failure must never fail a download.
async fn build_and_stream_zip(
    state: &AppState,
    headers: &HeaderMap,
    entries: Vec<FolderZipEntry>,
    archive_name: &str,
    mut event: open_drive_core::audit::ActivityEvent,
) -> AppResult<Response> {
    let total_bytes: u64 = entries.iter().map(|entry| entry.size_bytes).sum();
    let entry_count = entries.len();
    let zip_path = state
        .config
        .staging_dir
        .join(format!("zip-{}.zip", Id::new()));
    if let Some(parent) = zip_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let blobs = state.blobs.clone();
    let build_path = zip_path.clone();
    tokio::task::spawn_blocking(move || write_folder_zip(&build_path, &blobs, &entries)).await??;
    let zip_size = tokio::fs::metadata(&zip_path).await?.len();
    let file = match tokio::fs::File::open(&zip_path).await {
        Ok(file) => file,
        Err(err) => {
            let _ = std::fs::remove_file(&zip_path);
            return Err(err.into());
        }
    };
    event.details = serde_json::json!({
        "entry_count": entry_count,
        "total_bytes": total_bytes,
    });
    let db = state.db.clone();
    let meta = request_meta(headers);
    tokio::spawn(async move {
        let mut tx = match db.pool().begin().await {
            Ok(tx) => tx,
            Err(_) => return,
        };
        event.actor_ip = meta.actor_ip.clone();
        event.user_agent = meta.user_agent.clone();
        event.correlation_id = meta.correlation_id.clone();
        if open_drive_core::audit::record(&mut tx, &event)
            .await
            .is_ok()
        {
            let _ = tx.commit().await;
        }
    });
    let stream = ZipFileStream::new(ReaderStream::new(file), zip_path);
    let mut response_headers = HeaderMap::new();
    set_header(&mut response_headers, CONTENT_TYPE, FOLDER_ZIP_CONTENT_TYPE);
    set_header(&mut response_headers, CONTENT_LENGTH, &zip_size.to_string());
    set_header(
        &mut response_headers,
        CONTENT_DISPOSITION,
        &attachment_disposition(archive_name),
    );
    Ok((StatusCode::OK, response_headers, Body::from_stream(stream)).into_response())
}

/// `POST /api/v1/nodes/download-zip` — multi-node ZIP download
/// (FL-26 "final look"): `{"ids": [...]}` of files and folders; each
/// file contributes one entry, each folder its whole subtree. The
/// archive is `download.zip`, streamed as an attachment, Range-less.
/// An unknown id, a trashed id, or an unshared id fails the whole
/// request with 404 (no partial archive, no existence oracle); a
/// total size over the configured cap (`DOWNLOAD_ZIP_MAX_TOTAL_BYTES`)
/// is a validation error. The response is the same
/// `system.bulk_download` event as the folder ZIP, with
/// `target_type: "nodes"`.
pub(crate) async fn download_zip_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Json(req): Json<BulkIdsRequest>,
) -> AppResult<Response> {
    let actor = user.as_actor();
    let entries = collect_download_zip_entries(&state.db, &actor, &req.ids).await?;
    let event = open_drive_core::audit::ActivityEvent {
        actor_id: Some(actor.user_id.clone()),
        actor_kind: open_drive_core::audit::ActorKind::User,
        actor_label: None,
        actor_ip: None,
        user_agent: None,
        action: "system.bulk_download".to_string(),
        target_type: Some("nodes".to_string()),
        target_id: None,
        file_id: None,
        outcome: open_drive_core::audit::Outcome::Success,
        file_name_snapshot: Some(DOWNLOAD_ZIP_FILENAME.to_string()),
        file_path_snapshot: None,
        version_id: None,
        details: serde_json::Value::Null,
        correlation_id: None,
    };
    build_and_stream_zip(&state, &headers, entries, DOWNLOAD_ZIP_FILENAME, event).await
}

/// Bulk trash request body (FL-23): the ids to restore or delete.
/// Capped by the configured maximum in the service.
#[derive(Debug, Deserialize)]
pub struct BulkIdsRequest {
    pub ids: Vec<String>,
}

/// `POST /api/v1/trash/restore` — bulk restore (FL-23): one
/// transaction + one event per item, per-item results. See
/// [`restore_trash_bulk`].
pub(crate) async fn bulk_restore_trash_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Json(req): Json<BulkIdsRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let outcome = restore_trash_bulk(&state.db, &user.as_actor(), &meta, &req.ids).await?;
    Ok(Json(serde_json::to_value(outcome)?))
}

/// `POST /api/v1/trash/delete` — bulk permanent delete (FL-23):
/// same per-item shape as the bulk restore, through the
/// single-item permanent-delete path (retention window still
/// enforced per item). See [`delete_trash_bulk`].
pub(crate) async fn bulk_delete_trash_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Json(req): Json<BulkIdsRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let thumbnail_store = ThumbnailStore::from_blob_root(state.blobs.root());
    let outcome = delete_trash_bulk(
        &state.db,
        &user.as_actor(),
        &meta,
        &thumbnail_store,
        &req.ids,
    )
    .await?;
    Ok(Json(serde_json::to_value(outcome)?))
}

/// `Content-Disposition: attachment` for a file name. The `filename`
/// fallback is the name sanitised to printable ASCII; `filename*`
/// carries the exact name percent-encoded per RFC 5987, so non-ASCII
/// names survive.
pub(crate) fn attachment_disposition(file_name: &str) -> String {
    let fallback: String = file_name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for byte in file_name.as_bytes() {
        let byte = *byte;
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
            )
        {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

/// A folder ZIP streamed from its temp file, deleting the temp file
/// when the stream is exhausted or dropped (client disconnect, error).
/// Deletion is synchronous `std::fs::remove_file` — a metadata-only
/// call that never blocks on I/O.
struct ZipFileStream {
    inner: ReaderStream<tokio::fs::File>,
    path: PathBuf,
    cleaned: bool,
}

impl ZipFileStream {
    fn new(inner: ReaderStream<tokio::fs::File>, path: PathBuf) -> Self {
        Self {
            inner,
            path,
            cleaned: false,
        }
    }

    fn cleanup(&mut self) {
        if !self.cleaned {
            self.cleaned = true;
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Stream for ZipFileStream {
    type Item = <ReaderStream<tokio::fs::File> as Stream>::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        let next = Pin::new(&mut this.inner).poll_next(cx);
        match next {
            Poll::Ready(None) => {
                this.cleanup();
                Poll::Ready(None)
            }
            other => other,
        }
    }
}

impl Drop for ZipFileStream {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Shared range-response builder (FR-F4): full (200), ranged (206) or
/// unsatisfiable (416) from one resolved [`DownloadTarget`]. Reused by
/// the share-content endpoint (`routes::shares`), which serves the same
/// bytes without recording a `file.downloaded` event — that audit spawn
/// lives in [`download_handler`], NOT here. `attachment` adds
/// `Content-Disposition: attachment` (a download); without it the
/// response is inline and carries no `Content-Disposition` header.
pub(crate) async fn serve_download(
    state: &AppState,
    target: &DownloadTarget,
    headers: &HeaderMap,
    content_type: &str,
    attachment: bool,
) -> AppResult<Response> {
    // `If-Range` honoured: only a matching ETag (or `*`) keeps the
    // range; anything else falls back to the full response (FR-F4).
    let range = match headers.get(IF_RANGE) {
        Some(value) => match value.to_str() {
            Ok(if_range) if if_range == target.etag || if_range == "*" => {
                parse_range(header_value(headers, RANGE), target.size_bytes)
            }
            _ => RangeOutcome::Full,
        },
        None => parse_range(header_value(headers, RANGE), target.size_bytes),
    };
    match range {
        RangeOutcome::Full => {
            let stream = state
                .blobs
                .get(&target.blob_hash)
                .await?
                .ok_or(AppError::Internal)?;
            let mut response_headers = HeaderMap::new();
            set_header(&mut response_headers, CONTENT_TYPE, content_type);
            set_header(
                &mut response_headers,
                CONTENT_LENGTH,
                &target.size_bytes.to_string(),
            );
            set_header(&mut response_headers, ACCEPT_RANGES, "bytes");
            set_header(&mut response_headers, ETAG, &target.etag);
            if attachment {
                set_header(
                    &mut response_headers,
                    CONTENT_DISPOSITION,
                    &attachment_disposition(&target.name),
                );
            }
            Ok((StatusCode::OK, response_headers, Body::from_stream(stream)).into_response())
        }
        RangeOutcome::Ranged { start, end } => {
            let stream = state
                .blobs
                .get_range(&target.blob_hash, start, end)
                .await?
                .ok_or(AppError::Internal)?;
            let length = end - start + 1;
            let mut response_headers = HeaderMap::new();
            set_header(&mut response_headers, CONTENT_TYPE, content_type);
            set_header(&mut response_headers, CONTENT_LENGTH, &length.to_string());
            set_header(
                &mut response_headers,
                CONTENT_RANGE,
                &format!("bytes {start}-{end}/{}", target.size_bytes),
            );
            set_header(&mut response_headers, ACCEPT_RANGES, "bytes");
            set_header(&mut response_headers, ETAG, &target.etag);
            if attachment {
                set_header(
                    &mut response_headers,
                    CONTENT_DISPOSITION,
                    &attachment_disposition(&target.name),
                );
            }
            Ok((
                StatusCode::PARTIAL_CONTENT,
                response_headers,
                Body::from_stream(stream),
            )
                .into_response())
        }
        RangeOutcome::Unsatisfiable => {
            let mut response_headers = HeaderMap::new();
            set_header(
                &mut response_headers,
                CONTENT_RANGE,
                &format!("bytes */{}", target.size_bytes),
            );
            set_header(&mut response_headers, ACCEPT_RANGES, "bytes");
            set_header(&mut response_headers, ETAG, &target.etag);
            Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                response_headers,
                Body::empty(),
            )
                .into_response())
        }
    }
}

/// Read one header value as `&str`, if present and valid.
fn header_value(headers: &HeaderMap, name: axum::http::header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

/// Set a header, ignoring values that cannot parse (all values here are
/// server-generated and ASCII, so this never fires in practice).
fn set_header(headers: &mut HeaderMap, name: axum::http::header::HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

/// Folder-creation body: `{"kind": "folder", "name": ..., "parent_id": ...}`
/// (or the Drive-style `{"mimeType": "...folder", ...}` alias).
#[derive(Debug, Deserialize)]
pub struct CreateFolderRequest {
    pub kind: Option<String>,
    #[serde(rename = "mimeType")]
    pub mime_type: Option<String>,
    pub name: String,
    pub parent_id: Option<String>,
}

/// `POST /api/v1/files` — multipart small-file upload ONLY. The folder
/// payload that the removed `POST /v1/files` also accepted moved to
/// `POST /api/v1/folders`; a JSON body here is a validation failure,
/// not a folder. Multipart uploads count against the per-user
/// upload-create rate limit (Phase 1, item 1.10: 60/hour).
pub(crate) async fn upload_multipart_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    request: Request,
) -> AppResult<Response> {
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !content_type.starts_with("multipart/form-data") {
        return Err(AppError::validation_failed("upload.invalid_multipart"));
    }
    if let Some(retry_after) = crate::routes::rate_limit::check_upload_create(&state, &user.id) {
        return Ok(crate::routes::rate_limit::rate_limited_response(
            retry_after,
        ));
    }
    let file = upload_multipart(&state, &user, headers, request).await?;
    Ok((StatusCode::CREATED, Json(serde_json::to_value(file)?)).into_response())
}

/// `POST /api/v1/folders` — dedicated folder creation, split out from
/// the folder payload of `POST /files` (doc 12 §2 row #9). JSON only;
/// a non-folder payload is a validation failure.
pub(crate) async fn create_folder_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    request: Request,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let Json(req) = axum::Json::<CreateFolderRequest>::from_request(request, &state)
        .await
        .map_err(|_| AppError::validation_failed("file.invalid_create"))?;
    create_folder_inner(&state, &user, &headers, req).await
}

/// Shared folder-creation body for [`create_folder_handler`]: the
/// payload must describe a folder (`{"kind": "folder", ...}` or the
/// Drive-style folder MIME type); anything else is a validation failure.
async fn create_folder_inner(
    state: &AppState,
    user: &CurrentUser,
    headers: &HeaderMap,
    req: CreateFolderRequest,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let is_folder = req.kind.as_deref() == Some("folder")
        || req
            .mime_type
            .as_deref()
            .map(|mime| mime.to_ascii_lowercase().contains("folder"))
            .unwrap_or(false);
    if !is_folder {
        return Err(AppError::validation_failed("file.invalid_create"));
    }
    let meta = request_meta(headers);
    let folder = create_folder(
        &state.db,
        &user.as_actor(),
        &meta,
        req.parent_id.as_deref(),
        &req.name,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(serde_json::to_value(folder)?)))
}

/// Stream one multipart upload to a staging file and promote it, as
/// `actor`. Returns the created (or newly versioned) file. Shared with
/// the share file-drop endpoint (`routes::shares`), which uploads as
/// the share owner without an authenticated session — the caller is
/// responsible for authorising `actor`. `parent_override`, when set,
/// forces the destination folder (the share target) regardless of any
/// `parent_id`/`folder_id` form field; `None` lets the form decide.
pub(crate) async fn upload_multipart_as(
    state: &AppState,
    actor: &Actor,
    headers: HeaderMap,
    request: Request,
    parent_override: Option<&str>,
) -> AppResult<FileDto> {
    let mut multipart = Multipart::from_request(request, state)
        .await
        .map_err(|_| AppError::validation_failed("upload.invalid_multipart"))?;
    let staging_path = state.config.staging_dir.join(format!("{}.part", Id::new()));
    if let Some(parent) = staging_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut parent_id: Option<String> = None;
    let mut file_name: Option<String> = None;
    let mut relative_path: Option<String> = None;
    let mut staged: Option<std::path::PathBuf> = None;
    let mut size: u64 = 0;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| AppError::validation_failed("upload.invalid_multipart"))?
    {
        match field.name() {
            Some("parent_id") | Some("folder_id") => {
                let text = field
                    .text()
                    .await
                    .map_err(|_| AppError::validation_failed("upload.invalid_multipart"))?;
                if !text.trim().is_empty() {
                    parent_id = Some(text.trim().to_string());
                }
            }
            // FL-35: the file's path relative to the picked folder
            // (`webkitRelativePath`); the folder chain is created at
            // finalisation. Absent for plain file uploads.
            Some("relative_path") => {
                let text = field
                    .text()
                    .await
                    .map_err(|_| AppError::validation_failed("upload.invalid_multipart"))?;
                if !text.trim().is_empty() {
                    relative_path = Some(text.trim().to_string());
                }
            }
            Some("file") => {
                file_name = field.file_name().map(|name| name.to_string());
                let mut out = tokio::fs::File::create(&staging_path).await?;
                use tokio::io::AsyncWriteExt;
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|_| AppError::validation_failed("upload.invalid_multipart"))?
                {
                    size += chunk.len() as u64;
                    if size > SMALL_UPLOAD_MAX_BYTES {
                        drop(out);
                        let _ = tokio::fs::remove_file(&staging_path).await;
                        return Err(AppError::PayloadTooLarge);
                    }
                    out.write_all(&chunk).await?;
                }
                out.flush().await?;
                drop(out);
                staged = Some(staging_path.clone());
            }
            _ => {
                // Unknown fields are drained, not buffered: a stray
                // large field must not land in RAM.
                while let Some(_chunk) = field
                    .chunk()
                    .await
                    .map_err(|_| AppError::validation_failed("upload.invalid_multipart"))?
                {
                }
            }
        }
    }
    let Some(staging) = staged else {
        return Err(AppError::validation_failed("upload.missing_file"));
    };
    let name = file_name
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| AppError::validation_failed("upload.missing_filename"))?;
    // A caller-supplied destination (the share target) wins over the
    // form field: a file-drop client must not be able to redirect the
    // upload elsewhere by sending its own `parent_id`.
    let parent_id = parent_override.map(str::to_string).or(parent_id);
    let meta = request_meta(&headers);
    // FL-35: a folder upload resolves (creating as needed) the folder
    // chain from the relative path before finalisation.
    let parent_id = match relative_path.as_deref() {
        Some(path) if !path.is_empty() => {
            ensure_upload_path_folders(&state.db, actor, &meta, parent_id.as_deref(), path).await?
        }
        _ => parent_id,
    };
    let completed = finalize_upload(
        &state.db,
        &state.blobs,
        &state.jobs,
        actor,
        &meta,
        parent_id.as_deref(),
        &name,
        &staging,
        size,
        None,
        state.config.default_quota_bytes,
    )
    .await?;
    get_file_readable(&state.db, actor, &completed.file_id).await
}

/// Authenticated `POST /api/v1/files` multipart path: same upload, as the
/// session user.
async fn upload_multipart(
    state: &AppState,
    user: &CurrentUser,
    headers: HeaderMap,
    request: Request,
) -> AppResult<FileDto> {
    upload_multipart_as(state, &user.as_actor(), headers, request, None).await
}

/// Rename/move body: `{"name"?, "parent_id"?, "base_version": N}`.
/// `base_version` is required (FR-F5) and is the file's metadata
/// `version` (or the folder's `version`); a mismatch is a 409.
#[derive(Debug, Deserialize)]
pub struct PatchRequest {
    pub name: Option<String>,
    pub parent_id: Option<String>,
    pub base_version: i64,
}

pub(crate) async fn patch_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<PatchRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let actor = user.as_actor();
    if get_file_readable(&state.db, &actor, &id).await.is_ok() {
        let mut file = rename_or_move_file(
            &state.db,
            &actor,
            &meta,
            &id,
            req.name.as_deref(),
            req.parent_id.as_deref(),
            req.base_version,
        )
        .await?;
        enrich_file_favorites(&state.db, &user.id, std::slice::from_mut(&mut file)).await?;
        return Ok(Json(serde_json::to_value(file)?));
    }
    let folder = get_folder_readable(&state.db, &actor, &id).await?;
    if folder.is_deleted {
        return Err(AppError::NotFound);
    }
    let mut folder = rename_or_move_folder(
        &state.db,
        &actor,
        &meta,
        &id,
        req.name.as_deref(),
        req.parent_id.as_deref(),
        req.base_version,
    )
    .await?;
    // Aggregates are computed over the folder's owner's rows (FL-21).
    let owner_id = folder.owner_id.clone();
    enrich_folder_aggregates(
        &state.db,
        &owner_id,
        std::slice::from_mut(&mut folder),
        false,
    )
    .await?;
    enrich_folder_favorites(&state.db, &user.id, std::slice::from_mut(&mut folder)).await?;
    Ok(Json(serde_json::to_value(folder)?))
}

/// Delete query: `?permanent=true` permanently deletes (after the
/// retention window); otherwise the item is trashed.
#[derive(Debug, Deserialize)]
pub struct DeleteQuery {
    pub permanent: Option<bool>,
}

pub(crate) async fn delete_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> AppResult<StatusCode> {
    let meta = request_meta(&headers);
    let actor = user.as_actor();
    let permanent = query.permanent.unwrap_or(false);
    // Derived thumbnails live beside the blob tree; the permanent
    // delete path removes them after the row commit (item 2.6).
    let thumbnail_store = ThumbnailStore::from_blob_root(state.blobs.root());
    if let Ok(file) = get_file_any_state_readable(&state.db, &actor, &id).await {
        if file.is_deleted && !permanent {
            return Err(AppError::Conflict);
        }
        if permanent {
            permanently_delete_file(&state.db, &actor, &meta, &id, &thumbnail_store).await?;
        } else {
            trash_file(&state.db, &actor, &meta, &id).await?;
        }
        return Ok(StatusCode::NO_CONTENT);
    }
    let folder = get_folder_any_state_readable(&state.db, &actor, &id).await?;
    if folder.is_deleted && !permanent {
        return Err(AppError::Conflict);
    }
    if permanent {
        permanently_delete_folder(&state.db, &actor, &meta, &id, &thumbnail_store).await?;
    } else {
        trash_folder(&state.db, &actor, &meta, &id).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v1/trash/{id}` — permanent deletion of a trashed
/// item (doc 12 §2 row #29). Unlike `DELETE /nodes/{id}` there is no
/// `?permanent=` flag to read: this route IS the permanent delete, so
/// it always takes the permanent path. The service enforces the same
/// rules as the `?permanent=true` flag form: a live (untrashed) item
/// is a validation failure (`file.not_trashed`), and a freshly trashed
/// item is a 409 until the trash-retention window
/// ([`TRASH_RETENTION_DAYS`]) has passed.
pub(crate) async fn permanent_delete_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    let meta = request_meta(&headers);
    let actor = user.as_actor();
    let thumbnail_store = ThumbnailStore::from_blob_root(state.blobs.root());
    if get_file_any_state_readable(&state.db, &actor, &id)
        .await
        .is_ok()
    {
        permanently_delete_file(&state.db, &actor, &meta, &id, &thumbnail_store).await?;
        return Ok(StatusCode::NO_CONTENT);
    }
    permanently_delete_folder(&state.db, &actor, &meta, &id, &thumbnail_store).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn restore_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let actor = user.as_actor();
    if get_file_any_state_readable(&state.db, &actor, &id)
        .await
        .is_ok()
    {
        let mut file = restore_file(&state.db, &actor, &meta, &id).await?;
        enrich_file_favorites(&state.db, &user.id, std::slice::from_mut(&mut file)).await?;
        return Ok(Json(serde_json::to_value(file)?));
    }
    let mut folder = restore_folder(&state.db, &actor, &meta, &id).await?;
    // Aggregates are computed over the folder's owner's rows (FL-21).
    let owner_id = folder.owner_id.clone();
    enrich_folder_aggregates(
        &state.db,
        &owner_id,
        std::slice::from_mut(&mut folder),
        false,
    )
    .await?;
    enrich_folder_favorites(&state.db, &user.id, std::slice::from_mut(&mut folder)).await?;
    Ok(Json(serde_json::to_value(folder)?))
}

/// Versions listing query: cursor pagination + sort. `sort` must be
/// `version` (the only key) when given; `order` is `asc` / `desc`
/// (default).
#[derive(Debug, Deserialize)]
pub struct ListVersionsQuery {
    pub sort: Option<String>,
    pub order: Option<String>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

async fn list_versions_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<String>,
    Query(query): Query<ListVersionsQuery>,
) -> AppResult<Json<serde_json::Value>> {
    if let Some(sort) = query.sort.as_deref()
        && sort != "version"
    {
        return Err(AppError::validation_failed("list.invalid_sort"));
    }
    let order = match query.order.as_deref() {
        Some(value) => SortOrder::parse(value)?,
        None => SortOrder::Desc,
    };
    let page = PageParams {
        page_size: query.page_size,
        page_token: query.page_token,
    };
    let page = list_versions(&state.db, &user.as_actor(), &id, &page, order).await?;
    Ok(Json(serde_json::to_value(page)?))
}

async fn restore_version_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path((id, version_id)): Path<(String, String)>,
) -> AppResult<Json<serde_json::Value>> {
    let meta = request_meta(&headers);
    let version = restore_version(&state.db, &user.as_actor(), &meta, &id, &version_id).await?;
    Ok(Json(serde_json::to_value(version)?))
}
