//! Typed API client for `/v1` (doc 03 §5).
//!
//! One small fetch wrapper over `web-sys`, with `credentials: include`
//! so the first-party session cookie is sent (doc 02 FR-A2). The browser
//! never sees a full API key (doc 02 FR-E4 / NFR-S6): auth is the session
//! cookie, and share-preview calls use the share token in the URL path
//! only, never a secret header.
//!
//! Error handling maps the server's stable error `code` to a locale key
//! (`error.<code>`); raw server messages are never rendered to the user
//! (NFR-C2, NFR-S6). Unknown codes fall back to `error.generic`.
//!
//! Endpoint shapes are the doc 03 §5 contract. Where doc 03 §5 does not
//! define a shape the assumed shape is marked ASSUMED and listed as a
//! NEED in `crates/frontend/README.md`. Every DTO field has a serde
//! default so an extra/missing server field degrades instead of failing
//! the whole parse.

use std::collections::HashMap;

use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Headers, Request, RequestCredentials, RequestInit, Response};

use crate::constants::{
    API_BASE, CSRF_COOKIE_NAME, CSRF_HEADER_NAME, MILLIS_PER_DAY, PAGE_SIZE_DEFAULT,
    THUMBNAIL_GRID_PX, THUMBNAIL_LIGHTBOX_PX,
};
use crate::format::date_to_epoch_ms;
use crate::i18n::Locale;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A failed API call: HTTP status + the server's stable error code.
/// The code (not any message) is what the UI maps to locale text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    /// HTTP status code (0 = the request never reached the server).
    pub status: u16,
    /// Stable error code, e.g. `unauthorized`, `not_found`, `conflict`.
    pub code: String,
}

impl ApiError {
    /// Locale key for the user-facing error text.
    pub fn locale_key(&self) -> String {
        match self.code.as_str() {
            "unauthorized" => "error.unauthorized".to_string(),
            "forbidden" => "error.forbidden".to_string(),
            "not_found" => "error.not_found".to_string(),
            "conflict" => "error.conflict".to_string(),
            "validation_failed" => "error.validation_failed".to_string(),
            "payload_too_large" => "error.payload_too_large".to_string(),
            "rate_limited" => "error.rate_limited".to_string(),
            "csrf_failed" => "error.csrf_failed".to_string(),
            "offset_mismatch" => "error.offset_mismatch".to_string(),
            "share_password_required" => "error.share_password_required".to_string(),
            "share_expired" => "error.share_expired".to_string(),
            "share_revoked" => "error.share_revoked".to_string(),
            "network_error" => "error.network".to_string(),
            _ => "error.generic".to_string(),
        }
    }

    fn from_status(status: u16) -> Self {
        let code = match status {
            401 => "unauthorized",
            403 => "forbidden",
            404 => "not_found",
            409 => "conflict",
            413 => "payload_too_large",
            422 => "validation_failed",
            429 => "rate_limited",
            _ => "generic",
        };
        Self {
            status,
            code: code.to_string(),
        }
    }

    pub(crate) fn network() -> Self {
        Self {
            status: 0,
            code: "network_error".to_string(),
        }
    }
}

/// Session context: the signed-in user, or `None` when anonymous.
/// Provided at the app root; pages read it to decide auth redirects and
/// author-only affordances (edit/delete own comments).
pub fn provide_session() -> RwSignal<Option<UserProfile>> {
    let session: RwSignal<Option<UserProfile>> = RwSignal::new(None);
    provide_context(session);
    session
}

/// Read the session signal from context.
pub fn use_session() -> RwSignal<Option<UserProfile>> {
    expect_context::<RwSignal<Option<UserProfile>>>()
}

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

/// Honest per-file compression report (doc 02 FR-C9).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct CompressionInfo {
    /// Original size in bytes.
    pub original_size_bytes: u64,
    /// Compressed (derived) size in bytes, when a compressed copy exists.
    pub compressed_size_bytes: Option<u64>,
    /// Percent saved, when a compressed copy exists.
    pub saving_percent: Option<f64>,
    /// Quality setting that produced the copy, e.g. `JPEG quality 85`.
    pub quality_label: Option<String>,
    /// `lossless`, `visually_lossless` or `already_optimized` (FR-C9).
    pub mode: Option<String>,
    /// Whether EXIF/GPS was stripped on re-encode (FR-C11).
    pub exif_stripped: bool,
}

/// Deserialize a `u64` that the server may send as `null` (a nullable
/// number column): `null` and a missing field both read as `0`.
fn null_as_zero_u64<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<u64>::deserialize(deserializer)?;
    Ok(value.unwrap_or(0))
}

/// One file or folder row, as returned by `GET /v1/files`.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct FileItem {
    pub id: String,
    pub name: String,
    /// `file` or `folder`.
    pub kind: String,
    pub parent_id: Option<String>,
    pub folder_id: Option<String>,
    pub detected_mime: Option<String>,
    pub extension_mime: Option<String>,
    /// `image` | `audio` | `other` (doc 02 FR-D2).
    pub category: Option<String>,
    pub mime_mismatch: bool,
    /// Size of the current version. The server sends `number|null`
    /// (LEFT JOIN on versions); a null reads as `0` here so a single
    /// version-less row cannot fail the whole list parse.
    #[serde(deserialize_with = "null_as_zero_u64")]
    pub size_bytes: u64,
    /// Current content version. The server sends `number|null`; a null
    /// reads as `0` (see `size_bytes`).
    #[serde(deserialize_with = "null_as_zero_u64")]
    pub current_version: u64,
    /// Metadata version — the `base_version` for PATCH rename/move
    /// (FR-F5). Distinct from `current_version` (content version):
    /// a rename bumps this, never the content version.
    pub version: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_secs: Option<f64>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub track_no: Option<u32>,
    pub date_taken: Option<i64>,
    pub has_gps: bool,
    pub is_deleted: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub compression: Option<CompressionInfo>,
    /// Unread comment count for the current user (ASSUMED field; see
    /// NEED N7). Defaults to zero when the server does not send it.
    pub unread_comment_count: u64,
}

impl FileItem {
    pub fn is_folder(&self) -> bool {
        self.kind == "folder"
    }

    pub fn is_image(&self) -> bool {
        self.category.as_deref() == Some("image")
    }

    pub fn is_audio(&self) -> bool {
        self.category.as_deref() == Some("audio")
    }

    /// Video files (`category == "video"`; doc 02 §1.7 FR-D1, added
    /// for v0.2.0 by Abdullah's 2026-12-09 feedback). The backend
    /// category is added by the parallel backend round (see NEED N11
    /// in `crates/frontend/README.md`); until then no file classifies
    /// as video and the Videos view is empty.
    pub fn is_video(&self) -> bool {
        self.category.as_deref() == Some("video")
    }

    /// Effective MIME type for playback / preview decisions.
    pub fn mime(&self) -> String {
        self.detected_mime
            .clone()
            .or_else(|| self.extension_mime.clone())
            .unwrap_or_default()
    }

    /// Display title for audio tracks (stored tag title, else file name).
    pub fn track_title(&self) -> String {
        self.title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| self.name.clone())
    }

    /// Download URL. `variant` is `original` (default, FR-F7) or
    /// `compressed` for the derived copy (ASSUMED query param; NEED N4).
    pub fn content_url(&self, variant: &str) -> String {
        format!(
            "{API_BASE}/files/{}/content?variant={}",
            url_encode(&self.id),
            url_encode(variant)
        )
    }

    /// Thumbnail URL at the given pixel size (ASSUMED endpoint; NEED N3).
    /// Grid uses 256 px, the lightbox 1280 px (doc 02 FR-D4).
    pub fn thumbnail_url(&self, size_px: u32) -> String {
        format!(
            "{API_BASE}/files/{}/thumbnail?size={size_px}",
            url_encode(&self.id)
        )
    }

    /// Grid thumbnail (256 px).
    pub fn grid_thumbnail_url(&self) -> String {
        self.thumbnail_url(THUMBNAIL_GRID_PX)
    }

    /// Lightbox image (1280 px) — a separate, larger image than the grid
    /// thumbnail (doc 02 FR-D3).
    pub fn lightbox_url(&self) -> String {
        self.thumbnail_url(THUMBNAIL_LIGHTBOX_PX)
    }
}

/// Cursor-paginated list envelope (doc 02 FR-F8).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct ListResponse<T> {
    pub items: Vec<T>,
    pub next_page_token: Option<String>,
}

/// One file version (doc 02 FR-V1).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct FileVersion {
    pub id: String,
    pub version: u64,
    pub size_bytes: u64,
    pub created_at: i64,
    pub created_by: Option<String>,
}

/// Share-link creation request (doc 02 FR-S1/S2).
#[derive(Debug, Clone, Serialize, Default)]
#[serde(default)]
pub struct ShareCreateRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Optional expiry as epoch milliseconds (server `CreateShareRequest`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub hide_download: bool,
}

/// A share link, as returned by creation and by the file's link list.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct ShareLink {
    pub id: String,
    pub token: String,
    pub file_id: Option<String>,
    pub folder_id: Option<String>,
    pub role: String,
    pub has_password: bool,
    pub expires_at: Option<i64>,
    pub download_limit: Option<u32>,
    pub download_count: u64,
    pub hide_download: bool,
    pub label: Option<String>,
    pub created_at: i64,
}

impl ShareLink {
    /// Public URL of the share page, relative to the same origin.
    pub fn public_url(&self) -> String {
        format!("/s/{}", url_encode(&self.token))
    }
}

/// Public share metadata for `GET /v1/shares/{token}` (doc 03 §5).
/// The server shape is `ShareView`: the password flag is
/// `has_password`, the shared target arrives as `item` (a minimal
/// `{id, kind, name, detected_mime, category}` view, which parses into
/// [`FileItem`] with the remaining fields defaulted), and the link
/// `token` is echoed back. `session_token` is set only on the unlock
/// response (never on public metadata or preview).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct ShareInfo {
    pub token: String,
    pub role: String,
    #[serde(rename = "has_password")]
    pub requires_password: bool,
    pub expired: bool,
    pub revoked: bool,
    pub hide_download: bool,
    pub label: Option<String>,
    pub download_count: u64,
    pub download_limit: Option<u32>,
    #[serde(rename = "item")]
    pub file: Option<FileItem>,
    pub folder_id: Option<String>,
    pub expires_at: Option<i64>,
    pub session_token: Option<String>,
}

/// One comment (top-level or reply), doc 02 FR-M1/M4. A soft-deleted
/// comment arrives with `body: None` and `deleted: true` and renders
/// as a tombstone. Timestamps are epoch milliseconds.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct Comment {
    pub id: String,
    pub file_id: String,
    pub parent_comment_id: Option<String>,
    pub author_id: String,
    pub author_label: Option<String>,
    pub body: Option<String>,
    pub resolved: bool,
    pub edited_at: Option<i64>,
    pub deleted_at: Option<String>,
    pub deleted: bool,
    pub created_at: i64,
}

/// Comment list envelope (flattened from the server's thread page;
/// see [`list_comments`]). `last_read_comment_id` is not sent by the
/// server and stays `None`, so every loaded comment reads as unread
/// until the server-side marker advances on list (doc 02 FR-M5).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct CommentsResponse {
    pub comments: Vec<Comment>,
    pub last_read_comment_id: Option<String>,
}

/// One comment row as the server sends it (`CommentView`): epoch
/// millisecond timestamps and a `deleted` tombstone flag.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
struct ServerCommentView {
    id: String,
    file_id: String,
    parent_comment_id: Option<String>,
    author_id: String,
    body: Option<String>,
    resolved: bool,
    resolved_at: Option<i64>,
    edited_at: Option<i64>,
    deleted: bool,
    created_at: i64,
    updated_at: i64,
}

impl From<ServerCommentView> for Comment {
    fn from(view: ServerCommentView) -> Self {
        Self {
            id: view.id,
            file_id: view.file_id,
            parent_comment_id: view.parent_comment_id,
            author_id: view.author_id,
            author_label: None,
            body: view.body,
            resolved: view.resolved,
            edited_at: view.edited_at,
            deleted_at: None,
            deleted: view.deleted,
            created_at: view.created_at,
        }
    }
}

/// One thread of the server's comment page: a top-level comment plus
/// its replies (oldest first).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
struct ServerCommentThread {
    comment: ServerCommentView,
    replies: Vec<ServerCommentView>,
}

/// The server's comment page (`GET /v1/files/{id}/comments`):
/// threads, the caller's unread count before this read advanced their
/// marker, and the cursor for the next page.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
struct ServerCommentsPage {
    threads: Vec<ServerCommentThread>,
    unread_count: i64,
    next_page_token: Option<String>,
}

/// One activity event (doc 02 FR-L1/L3). `key` + `params` are the
/// server-side template key and parameters (Nextcloud rich-subject
/// pattern); the UI never renders a raw stored payload. The server
/// sends the timestamp as `occurred_at_ms` (epoch milliseconds) and
/// the UTC calendar day as `day` (`YYYY-MM-DD`, used for grouping).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct ActivityEvent {
    pub seq: u64,
    pub id: String,
    pub event_type: String,
    pub key: Option<String>,
    pub params: Option<HashMap<String, serde_json::Value>>,
    pub actor_label: Option<String>,
    pub file_name_snapshot: Option<String>,
    pub file_path_snapshot: Option<String>,
    #[serde(rename = "occurred_at_ms")]
    pub occurred_at: i64,
    pub day: String,
    pub file_id: Option<String>,
}

/// Search result row (doc 02 FR-Q1). The server renders `excerpt`
/// (`snippet()` over the content) and `name_highlight` (`highlight()`
/// over the name) with match markers; `snippet` is kept for shape
/// compatibility and is unused.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct SearchResult {
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    pub snippet: Option<String>,
    pub excerpt: Option<String>,
    pub name_highlight: Option<String>,
    pub score: Option<f64>,
}

/// The signed-in user's profile + settings (doc 02 FR-C1/FR-C6).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct UserProfile {
    pub id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub role: String,
    pub quota_bytes: Option<u64>,
    pub quota_used_bytes: u64,
    pub version_storage_bytes: u64,
    pub compression_preset: Option<String>,
    pub jpeg_quality: Option<u8>,
    pub png_level: Option<u8>,
    pub strip_metadata: Option<bool>,
    /// Legacy only: the `keep_original` setting was removed in Phase 1
    /// (the original is always kept). The field stays so a legacy blob
    /// still deserialises, but nothing reads it and nothing sends it.
    pub keep_original: Option<bool>,
    pub language: Option<String>,
    /// The nested `settings` object the server returns (`users.settings`
    /// JSON). The per-format keys (`jpeg_quality`, `png_level`,
    /// `strip_metadata`, `language`) live here; the flat fields above
    /// are forward-compat only and stay `None` for now — read through
    /// `setting_u8` / `setting_bool`.
    pub settings: Option<serde_json::Value>,
}

impl UserProfile {
    /// Read a numeric setting out of the nested `settings` object.
    pub fn setting_u8(&self, key: &str) -> Option<u8> {
        self.settings
            .as_ref()?
            .get(key)?
            .as_u64()
            .map(|value| value as u8)
    }

    /// Read a boolean setting out of the nested `settings` object.
    pub fn setting_bool(&self, key: &str) -> Option<bool> {
        self.settings.as_ref()?.get(key)?.as_bool()
    }
}

/// The `{"user": ...}` envelope the auth/user endpoints return
/// (`GET /v1/users/me`, `POST /v1/auth/login`, `POST /v1/auth/register`,
/// `PATCH /v1/users/me`).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
struct UserResponse {
    user: UserProfile,
}

/// Settings patch for `PATCH /v1/users/me`. Only set fields are sent.
/// (`keep_original` is deliberately absent: the setting was removed in
/// Phase 1 — the original is always kept — so the page never sends it.)
#[derive(Debug, Clone, Serialize, Default)]
#[serde(default)]
pub struct SettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compression_preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jpeg_quality: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub png_level: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strip_metadata: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// Quota summary (doc 02 FR-V4: current versions vs version storage).
/// The server sends `used_bytes` for current-version usage and
/// `versions_bytes` for older-version storage; `GET /v1/users/me/quota`
/// wraps this in `{"quota": ...}` (see [`QuotaResponse`]).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct QuotaInfo {
    pub quota_bytes: Option<u64>,
    pub used_bytes: u64,
    #[serde(rename = "versions_bytes")]
    pub version_storage_bytes: u64,
}

/// The `GET /v1/users/me/quota` envelope: the quota summary nested
/// under `"quota"`.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
struct QuotaResponse {
    quota: QuotaInfo,
}

// ---------------------------------------------------------------------------
// Fetch plumbing
// ---------------------------------------------------------------------------

/// Percent-encode a path/query value (RFC 3986 unreserved set kept bare).
pub fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Sleep helper for retries / debouncing, via `setTimeout`.
pub async fn sleep_ms(ms: u64) {
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        if let Some(window) = web_sys::window() {
            let _ =
                window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms as i32);
        }
    });
    let _ = JsFuture::from(promise).await;
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ErrorBody {
    code: Option<String>,
    error: Option<String>,
    message: Option<String>,
}

/// Read the CSRF token from `document.cookie` (Phase 1, item 1.9).
/// `None` when the cookie is absent — anonymous, or a session created
/// before CSRF landed (the next authenticated GET mints the cookie, so
/// a missing token only ever delays the first mutation after login).
/// The cookie lives on `HtmlDocument` in web-sys, not `Document`.
pub fn csrf_token() -> Option<String> {
    let document = web_sys::window()?.document()?;
    let html_document: web_sys::HtmlDocument = document.dyn_into().ok()?;
    let cookies = html_document.cookie().ok()?;
    cookies.split(';').find_map(|part| {
        let part = part.trim();
        part.strip_prefix(&format!("{CSRF_COOKIE_NAME}="))
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

/// Whether `method` is a state-changing HTTP method (CSRF-checked
/// server-side for cookie-authenticated callers; safe methods never
/// carry a token).
fn is_mutating_method(method: &str) -> bool {
    matches!(method, "POST" | "PUT" | "PATCH" | "DELETE")
}

/// Raw request: returns `(status, body_text)`. `content_type` is omitted
/// for `FormData` bodies so the browser sets the multipart boundary.
/// State-changing requests carry the CSRF token from
/// [`csrf_token`] (Phase 1, item 1.9) when one is present; safe
/// methods and anonymous calls send no token header.
async fn fetch_raw(
    method: &str,
    url: &str,
    body: Option<wasm_bindgen::JsValue>,
    content_type: Option<&str>,
) -> Result<(u16, String), ApiError> {
    let opts = RequestInit::new();
    opts.set_method(method);
    opts.set_credentials(RequestCredentials::Include);
    let headers = Headers::new().map_err(|_| ApiError::network())?;
    if let Some(content_type) = content_type {
        headers
            .set("Content-Type", content_type)
            .map_err(|_| ApiError::network())?;
    }
    if is_mutating_method(method)
        && let Some(token) = csrf_token()
    {
        headers
            .set(CSRF_HEADER_NAME, &token)
            .map_err(|_| ApiError::network())?;
    }
    opts.set_headers(&headers);
    if let Some(body) = body {
        opts.set_body(&body);
    }
    let request = Request::new_with_str_and_init(url, &opts).map_err(|_| ApiError::network())?;
    let window = web_sys::window().ok_or_else(ApiError::network)?;
    let response_value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|_| ApiError::network())?;
    let response: Response = response_value.dyn_into().map_err(|_| ApiError::network())?;
    let status = response.status();
    let text_value = JsFuture::from(response.text().map_err(|_| ApiError::network())?)
        .await
        .map_err(|_| ApiError::network())?;
    Ok((status, text_value.as_string().unwrap_or_default()))
}

/// Parse an error body into an [`ApiError`]; falls back to the status.
fn error_from_response(status: u16, body: &str) -> ApiError {
    if let Ok(parsed) = serde_json::from_str::<ErrorBody>(body)
        && let Some(code) = parsed.code.or(parsed.error).or(parsed.message)
    {
        return ApiError {
            status,
            code: code.trim().to_string(),
        };
    }
    ApiError::from_status(status)
}

/// JSON request with a JSON response body.
pub async fn fetch_json<T: for<'de> Deserialize<'de>>(
    method: &str,
    url: &str,
    json_body: Option<&str>,
) -> Result<T, ApiError> {
    let body = json_body.map(wasm_bindgen::JsValue::from_str);
    let (status, text) = fetch_raw(method, url, body, Some("application/json")).await?;
    if !(200..300).contains(&status) {
        return Err(error_from_response(status, &text));
    }
    serde_json::from_str(&text).map_err(|_| ApiError {
        status,
        code: "generic".to_string(),
    })
}

/// JSON request with no response body expected (204 / empty 200).
pub async fn fetch_empty(method: &str, url: &str, json_body: Option<&str>) -> Result<(), ApiError> {
    let body = json_body.map(wasm_bindgen::JsValue::from_str);
    let (status, text) = fetch_raw(method, url, body, Some("application/json")).await?;
    if !(200..300).contains(&status) {
        return Err(error_from_response(status, &text));
    }
    Ok(())
}

/// Raw `Response` (status + headers + text) for tus, which reads the
/// `Upload-Offset` / `Location` headers instead of a JSON body.
/// State-changing requests carry the CSRF token from [`csrf_token`]
/// (Phase 1, item 1.9) when one is present, exactly like
/// [`fetch_raw`]; safe methods send no token header.
pub async fn fetch_response(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<wasm_bindgen::JsValue>,
) -> Result<Response, ApiError> {
    let opts = RequestInit::new();
    opts.set_method(method);
    opts.set_credentials(RequestCredentials::Include);
    let csrf = is_mutating_method(method).then(csrf_token).flatten();
    if !headers.is_empty() || csrf.is_some() {
        let header_map = Headers::new().map_err(|_| ApiError::network())?;
        for (name, value) in headers {
            header_map
                .set(name, value)
                .map_err(|_| ApiError::network())?;
        }
        if let Some(token) = csrf {
            header_map
                .set(CSRF_HEADER_NAME, &token)
                .map_err(|_| ApiError::network())?;
        }
        opts.set_headers(&header_map);
    }
    if let Some(body) = body {
        opts.set_body(&body);
    }
    let request = Request::new_with_str_and_init(url, &opts).map_err(|_| ApiError::network())?;
    let window = web_sys::window().ok_or_else(ApiError::network)?;
    let response_value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|_| ApiError::network())?;
    response_value.dyn_into().map_err(|_| ApiError::network())
}

/// Read a response header (tus `Upload-Offset`, `Location`, ...).
pub fn response_header(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .ok()
        .flatten()
        .filter(|value| !value.is_empty())
}

/// Read a response body as text.
pub async fn response_text(response: &Response) -> String {
    match response.text() {
        Ok(promise) => JsFuture::from(promise)
            .await
            .ok()
            .and_then(|value| value.as_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Files and folders (doc 03 §5)
// ---------------------------------------------------------------------------

/// List files in a folder, optionally filtered by category, with cursor
/// pagination (doc 02 FR-F8). `trash` lists the trash view (ASSUMED
/// `trash=true` param; NEED N2).
pub async fn list_files(
    parent_id: Option<&str>,
    category: Option<&str>,
    trash: bool,
    page_token: Option<&str>,
) -> Result<ListResponse<FileItem>, ApiError> {
    let mut pairs: Vec<(String, String)> =
        vec![("page_size".to_string(), PAGE_SIZE_DEFAULT.to_string())];
    if let Some(parent_id) = parent_id {
        pairs.push(("parent_id".to_string(), parent_id.to_string()));
    }
    if let Some(category) = category {
        pairs.push(("category".to_string(), category.to_string()));
    }
    if trash {
        pairs.push(("trash".to_string(), "true".to_string()));
    }
    if let Some(token) = page_token {
        pairs.push(("page_token".to_string(), token.to_string()));
    }
    let query = pairs
        .iter()
        .map(|(key, value)| format!("{}={}", url_encode(key), url_encode(value)))
        .collect::<Vec<String>>()
        .join("&");
    fetch_json::<ListResponse<FileItem>>("GET", &format!("{API_BASE}/files?{query}"), None).await
}

/// Cursor-paginated live files marked favorite by the signed-in user.
pub async fn list_favorites(page_token: Option<&str>) -> Result<ListResponse<FileItem>, ApiError> {
    let query = match page_token {
        Some(token) => format!(
            "page_size={PAGE_SIZE_DEFAULT}&page_token={}",
            url_encode(token)
        ),
        None => format!("page_size={PAGE_SIZE_DEFAULT}"),
    };
    fetch_json::<ListResponse<FileItem>>("GET", &format!("{API_BASE}/favorites?{query}"), None)
        .await
}

/// Mark a file as favorite. The server operation is idempotent.
pub async fn add_favorite(file_id: &str) -> Result<(), ApiError> {
    fetch_empty(
        "PUT",
        &format!("{API_BASE}/files/{}/favorite", url_encode(file_id)),
        None,
    )
    .await
}

/// Remove a favorite. The server operation is idempotent.
pub async fn remove_favorite(file_id: &str) -> Result<(), ApiError> {
    fetch_empty(
        "DELETE",
        &format!("{API_BASE}/files/{}/favorite", url_encode(file_id)),
        None,
    )
    .await
}

/// Fetch one file's metadata.
pub async fn get_file(id: &str) -> Result<FileItem, ApiError> {
    fetch_json::<FileItem>("GET", &format!("{API_BASE}/files/{}", url_encode(id)), None).await
}

/// Create a folder (doc 03 §5: `POST /v1/files` with a folder mime type;
/// ASSUMED mime value; NEED N2).
pub async fn create_folder(name: &str, parent_id: Option<&str>) -> Result<FileItem, ApiError> {
    let body = serde_json::json!({
        "name": name,
        "parent_id": parent_id,
        "mimeType": "application/vnd.open-drive.folder",
    });
    fetch_json::<FileItem>(
        "POST",
        &format!("{API_BASE}/files"),
        Some(&body.to_string()),
    )
    .await
}

/// Rename / move a file or folder (doc 02 FR-F5: `base_version` for
/// optimistic concurrency; a stale base returns 409).
pub async fn update_file(
    id: &str,
    name: Option<&str>,
    parent_id: Option<&str>,
    base_version: u64,
) -> Result<FileItem, ApiError> {
    let body = serde_json::json!({
        "name": name,
        "parent_id": parent_id,
        "base_version": base_version,
    });
    fetch_json::<FileItem>(
        "PATCH",
        &format!("{API_BASE}/files/{}", url_encode(id)),
        Some(&body.to_string()),
    )
    .await
}

/// Move a file or folder to trash (`permanent=true` permanently deletes;
/// doc 02 FR-F6).
pub async fn delete_file(id: &str, permanent: bool) -> Result<(), ApiError> {
    let suffix = if permanent { "?permanent=true" } else { "" };
    fetch_empty(
        "DELETE",
        &format!("{API_BASE}/files/{}{suffix}", url_encode(id)),
        None,
    )
    .await
}

/// Restore a trashed file (ASSUMED endpoint; NEED N2).
pub async fn restore_file(id: &str) -> Result<FileItem, ApiError> {
    fetch_json::<FileItem>(
        "POST",
        &format!("{API_BASE}/files/{}/restore", url_encode(id)),
        None,
    )
    .await
}

/// List a file's versions (doc 03 §5).
pub async fn list_versions(id: &str) -> Result<ListResponse<FileVersion>, ApiError> {
    fetch_json::<ListResponse<FileVersion>>(
        "GET",
        &format!("{API_BASE}/files/{}/versions", url_encode(id)),
        None,
    )
    .await
}

/// Restore an old version (doc 03 §5).
pub async fn restore_version(id: &str, version_id: &str) -> Result<FileItem, ApiError> {
    fetch_json::<FileItem>(
        "POST",
        &format!(
            "{API_BASE}/files/{}/versions/{}/restore",
            url_encode(id),
            url_encode(version_id)
        ),
        None,
    )
    .await
}

/// Small-file multipart upload (doc 02 FR-F2 (a)). The file bytes travel
/// as `FormData`; no `Content-Type` is set by hand (boundary).
pub async fn upload_small(
    parent_id: Option<&str>,
    file: &web_sys::File,
) -> Result<FileItem, ApiError> {
    let form = web_sys::FormData::new().map_err(|_| ApiError::network())?;
    form.append_with_blob_and_filename("file", file, &file.name())
        .map_err(|_| ApiError::network())?;
    if let Some(parent_id) = parent_id {
        form.append_with_str("parent_id", parent_id)
            .map_err(|_| ApiError::network())?;
    }
    let body: wasm_bindgen::JsValue = form.into();
    let (status, text) = fetch_raw("POST", &format!("{API_BASE}/files"), Some(body), None).await?;
    if !(200..300).contains(&status) {
        return Err(error_from_response(status, &text));
    }
    serde_json::from_str(&text).map_err(|_| ApiError {
        status,
        code: "generic".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Shares (doc 03 §5)
// ---------------------------------------------------------------------------

/// Create a share link for a file or folder.
pub async fn create_share(request: &ShareCreateRequest) -> Result<ShareLink, ApiError> {
    let body = serde_json::to_string(request).map_err(|_| ApiError {
        status: 0,
        code: "generic".to_string(),
    })?;
    fetch_json::<ShareLink>("POST", &format!("{API_BASE}/shares"), Some(&body)).await
}

/// List a file's share links (ASSUMED endpoint; NEED N5).
pub async fn list_shares(file_id: &str) -> Result<ListResponse<ShareLink>, ApiError> {
    fetch_json::<ListResponse<ShareLink>>(
        "GET",
        &format!("{API_BASE}/files/{}/shares", url_encode(file_id)),
        None,
    )
    .await
}

/// Revoke a share link (doc 03 §5).
pub async fn revoke_share(share_id: &str) -> Result<(), ApiError> {
    fetch_empty(
        "DELETE",
        &format!("{API_BASE}/shares/{}", url_encode(share_id)),
        None,
    )
    .await
}

/// Public share metadata (no auth; doc 03 §5).
pub async fn get_share(token: &str) -> Result<ShareInfo, ApiError> {
    fetch_json::<ShareInfo>(
        "GET",
        &format!("{API_BASE}/shares/{}", url_encode(token)),
        None,
    )
    .await
}

/// Unlock a password-protected share (doc 03 §5). Returns the share
/// metadata with the minted session attached (`session_token`); a wrong
/// password is a 401/403 with a code.
pub async fn unlock_share(token: &str, password: &str) -> Result<ShareInfo, ApiError> {
    let body = serde_json::json!({ "password": password });
    fetch_json::<ShareInfo>(
        "POST",
        &format!("{API_BASE}/shares/{}/unlock", url_encode(token)),
        Some(&body.to_string()),
    )
    .await
}

/// Upload a file into a file-drop (`uploader`) share (ASSUMED endpoint;
/// NEED N5). No listing is ever fetched for this role (doc 02 FR-S1).
/// `session` is the unlock session token for password-protected links;
/// when present it travels as a `?session=` query parameter.
pub async fn upload_to_share(
    token: &str,
    file: &web_sys::File,
    session: Option<&str>,
) -> Result<FileItem, ApiError> {
    let form = web_sys::FormData::new().map_err(|_| ApiError::network())?;
    form.append_with_blob_and_filename("file", file, &file.name())
        .map_err(|_| ApiError::network())?;
    let body: wasm_bindgen::JsValue = form.into();
    let mut url = format!("{API_BASE}/shares/{}/upload", url_encode(token));
    if let Some(session) = session {
        url.push_str(&format!("?session={}", url_encode(session)));
    }
    let (status, text) = fetch_raw("POST", &url, Some(body), None).await?;
    if !(200..300).contains(&status) {
        return Err(error_from_response(status, &text));
    }
    serde_json::from_str(&text).map_err(|_| ApiError {
        status,
        code: "generic".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Comments (doc 03 §5)
// ---------------------------------------------------------------------------

/// Fetch a file's comment threads (one level; doc 02 FR-M1). The
/// server returns `{threads, unread_count, next_page_token}`; threads
/// are flattened here into [`CommentsResponse::comments`] — each
/// top-level comment followed by its replies, with the replies'
/// `parent_comment_id` set to the thread comment's id. The server does
/// not send `last_read_comment_id` (it advances the read marker on
/// list instead), so it stays `None`.
pub async fn list_comments(file_id: &str) -> Result<CommentsResponse, ApiError> {
    // `include_deleted=true`: deleted top-level comments must come
    // back as tombstones (FR-M4) — without it the server omits them
    // and a just-deleted comment vanishes instead of rendering the
    // "Comment deleted" tombstone.
    let page = fetch_json::<ServerCommentsPage>(
        "GET",
        &format!(
            "{API_BASE}/files/{}/comments?include_deleted=true",
            url_encode(file_id)
        ),
        None,
    )
    .await?;
    let mut comments = Vec::new();
    for thread in page.threads {
        let top_id = thread.comment.id.clone();
        comments.push(Comment::from(thread.comment));
        for reply in thread.replies {
            let mut reply = Comment::from(reply);
            reply.parent_comment_id = Some(top_id.clone());
            comments.push(reply);
        }
    }
    Ok(CommentsResponse {
        comments,
        last_read_comment_id: None,
    })
}

/// Post a top-level comment.
pub async fn post_comment(file_id: &str, body: &str) -> Result<Comment, ApiError> {
    let payload = serde_json::json!({ "body": body });
    fetch_json::<Comment>(
        "POST",
        &format!("{API_BASE}/files/{}/comments", url_encode(file_id)),
        Some(&payload.to_string()),
    )
    .await
}

/// Post a reply, or resolve/reopen a thread (doc 03 §5: the reply
/// endpoint carries an optional `{"action": "resolve" | "reopen"}`).
pub async fn post_reply(
    file_id: &str,
    comment_id: &str,
    body: Option<&str>,
    action: Option<&str>,
) -> Result<Comment, ApiError> {
    let payload = serde_json::json!({ "body": body, "action": action });
    fetch_json::<Comment>(
        "POST",
        &format!(
            "{API_BASE}/files/{}/comments/{}/replies",
            url_encode(file_id),
            url_encode(comment_id)
        ),
        Some(&payload.to_string()),
    )
    .await
}

/// Edit a comment (author only; sets `edited_at`, doc 02 FR-M4).
pub async fn edit_comment(
    file_id: &str,
    comment_id: &str,
    body: &str,
) -> Result<Comment, ApiError> {
    let payload = serde_json::json!({ "body": body });
    fetch_json::<Comment>(
        "PATCH",
        &format!(
            "{API_BASE}/files/{}/comments/{}",
            url_encode(file_id),
            url_encode(comment_id)
        ),
        Some(&payload.to_string()),
    )
    .await
}

/// Soft-delete a comment (author or file owner; renders as a tombstone,
/// doc 02 FR-M4).
pub async fn delete_comment(file_id: &str, comment_id: &str) -> Result<(), ApiError> {
    fetch_empty(
        "DELETE",
        &format!(
            "{API_BASE}/files/{}/comments/{}",
            url_encode(file_id),
            url_encode(comment_id)
        ),
        None,
    )
    .await
}

/// Advance the reader's read marker (ASSUMED endpoint; NEED N7).
/// Failures are best-effort and ignored by the caller.
pub async fn mark_comments_read(file_id: &str, last_read_comment_id: &str) -> Result<(), ApiError> {
    let payload = serde_json::json!({ "last_read_comment_id": last_read_comment_id });
    fetch_empty(
        "POST",
        &format!("{API_BASE}/files/{}/comments/read", url_encode(file_id)),
        Some(&payload.to_string()),
    )
    .await
}

/// The server's per-file timeline page (`GET /v1/files/{id}/activity`):
/// rows arrive under `rows`, not `items`.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
struct ServerTimelinePage {
    rows: Vec<ActivityEvent>,
    next_page_token: Option<String>,
}

/// One row of the server's comprehensive log (`LogRowView`,
/// `GET /v1/activity`): the event type arrives as `action`, template
/// parameters as `details`, and there is no `day` — the caller derives
/// it from `occurred_at_ms`.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
struct ServerLogRow {
    seq: u64,
    id: String,
    #[serde(rename = "occurred_at_ms")]
    occurred_at: i64,
    actor_label: Option<String>,
    action: String,
    details: serde_json::Value,
    file_id: Option<String>,
    file_name_snapshot: Option<String>,
    file_path_snapshot: Option<String>,
}

impl ServerLogRow {
    /// Map a log row onto the shared [`ActivityEvent`] shape: `action`
    /// becomes the template `key`, `details` the template `params`,
    /// and `day` is derived from the timestamp (UTC).
    fn into_event(self) -> ActivityEvent {
        let params = match self.details {
            serde_json::Value::Object(map) => Some(
                map.into_iter()
                    .collect::<HashMap<String, serde_json::Value>>(),
            ),
            _ => None,
        };
        let day = crate::format::format_timestamp_ms(self.occurred_at)
            .get(..10)
            .unwrap_or("")
            .to_string();
        ActivityEvent {
            seq: self.seq,
            id: self.id,
            event_type: String::new(),
            key: Some(self.action),
            params,
            actor_label: self.actor_label,
            file_name_snapshot: self.file_name_snapshot,
            file_path_snapshot: self.file_path_snapshot,
            occurred_at: self.occurred_at,
            day,
            file_id: self.file_id,
        }
    }
}

/// The server's comprehensive-log page (`GET /v1/activity`): rows
/// arrive under `rows`, not `items`.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
struct ServerLogPage {
    rows: Vec<ServerLogRow>,
    next_page_token: Option<String>,
}

// ---------------------------------------------------------------------------
// Activity (doc 03 §5)
// ---------------------------------------------------------------------------

/// Per-file timeline (doc 02 FR-L1/L5), cursor-paginated. The server
/// returns `{rows, days, next_page_token}`; rows are mapped onto the
/// shared [`ListResponse`] shape here.
pub async fn list_file_activity(
    file_id: &str,
    page_token: Option<&str>,
) -> Result<ListResponse<ActivityEvent>, ApiError> {
    let query = match page_token {
        Some(token) => format!(
            "?page_size={PAGE_SIZE_DEFAULT}&page_token={}",
            url_encode(token)
        ),
        None => format!("?page_size={PAGE_SIZE_DEFAULT}"),
    };
    let page = fetch_json::<ServerTimelinePage>(
        "GET",
        &format!("{API_BASE}/files/{}/activity{query}", url_encode(file_id)),
        None,
    )
    .await?;
    Ok(ListResponse {
        items: page.rows,
        next_page_token: page.next_page_token,
    })
}

/// Comprehensive log with filters (doc 02 FR-L6). `category` is one of
/// the event-catalogue categories; `from`/`to` are ISO dates
/// ("YYYY-MM-DD") from the date inputs. They are converted here to
/// epoch-ms day bounds — `from` = start of day, `to` = end of day
/// inclusive — because the server's `LogQuery` expects epoch
/// milliseconds, never date strings. The server returns
/// `{rows, next_page_token}` with `LogRowView` rows; rows are mapped
/// onto the shared [`ListResponse`] shape here (the template `key` comes
/// from the row's `action`, `day` is derived from the timestamp).
pub async fn list_activity(
    category: Option<&str>,
    action: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
    page_token: Option<&str>,
) -> Result<ListResponse<ActivityEvent>, ApiError> {
    let mut pairs: Vec<(String, String)> =
        vec![("page_size".to_string(), PAGE_SIZE_DEFAULT.to_string())];
    if let Some(category) = category {
        pairs.push(("category".to_string(), category.to_string()));
    }
    if let Some(action) = action {
        pairs.push(("action".to_string(), action.to_string()));
    }
    if let Some(from) = from
        && let Some(from_ms) = date_to_epoch_ms(from)
    {
        pairs.push(("from".to_string(), from_ms.to_string()));
    }
    if let Some(to) = to
        && let Some(to_ms) = date_to_epoch_ms(to)
    {
        // End of the day, inclusive (the server filters
        // `occurred_at <= to`).
        pairs.push(("to".to_string(), (to_ms + MILLIS_PER_DAY - 1).to_string()));
    }
    if let Some(token) = page_token {
        pairs.push(("page_token".to_string(), token.to_string()));
    }
    let query = pairs
        .iter()
        .map(|(key, value)| format!("{}={}", url_encode(key), url_encode(value)))
        .collect::<Vec<String>>()
        .join("&");
    let page =
        fetch_json::<ServerLogPage>("GET", &format!("{API_BASE}/activity?{query}"), None).await?;
    Ok(ListResponse {
        items: page
            .rows
            .into_iter()
            .map(ServerLogRow::into_event)
            .collect(),
        next_page_token: page.next_page_token,
    })
}

// ---------------------------------------------------------------------------
// Search (doc 03 §5)
// ---------------------------------------------------------------------------

/// BM25 search over name + content (doc 02 FR-Q1). The server sanitises
/// the query for FTS5 `MATCH` (FR-Q3); the UI sends the raw query.
pub async fn search(
    query: &str,
    page_token: Option<&str>,
) -> Result<ListResponse<SearchResult>, ApiError> {
    let mut pairs: Vec<(String, String)> = vec![
        ("q".to_string(), query.to_string()),
        ("page_size".to_string(), PAGE_SIZE_DEFAULT.to_string()),
    ];
    if let Some(token) = page_token {
        pairs.push(("page_token".to_string(), token.to_string()));
    }
    let query_string = pairs
        .iter()
        .map(|(key, value)| format!("{}={}", url_encode(key), url_encode(value)))
        .collect::<Vec<String>>()
        .join("&");
    fetch_json::<ListResponse<SearchResult>>(
        "GET",
        &format!("{API_BASE}/search?{query_string}"),
        None,
    )
    .await
}

// ---------------------------------------------------------------------------
// Auth + users (doc 03 §5)
// ---------------------------------------------------------------------------

/// Register with email + password (doc 02 FR-A1). The server returns
/// `{"user": ...}`; the inner profile is returned.
pub async fn register(
    email: &str,
    password: &str,
    display_name: &str,
) -> Result<UserProfile, ApiError> {
    let body = serde_json::json!({
        "email": email,
        "password": password,
        "display_name": display_name,
    });
    let response = fetch_json::<UserResponse>(
        "POST",
        &format!("{API_BASE}/auth/register"),
        Some(&body.to_string()),
    )
    .await?;
    Ok(response.user)
}

/// Log in (doc 02 FR-A1). The session is a cookie; nothing is stored in
/// JS (doc 02 FR-A2). The server returns `{"user": ...}`; the inner
/// profile is returned.
pub async fn login(email: &str, password: &str) -> Result<UserProfile, ApiError> {
    let body = serde_json::json!({ "email": email, "password": password });
    let response = fetch_json::<UserResponse>(
        "POST",
        &format!("{API_BASE}/auth/login"),
        Some(&body.to_string()),
    )
    .await?;
    Ok(response.user)
}

/// Log out; the session is revoked server-side (doc 02 FR-A3).
pub async fn logout() -> Result<(), ApiError> {
    fetch_empty("POST", &format!("{API_BASE}/auth/logout"), None).await
}

/// Change password (ASSUMED endpoint; NEED N6).
pub async fn change_password(current: &str, new: &str) -> Result<(), ApiError> {
    let body = serde_json::json!({ "current_password": current, "new_password": new });
    fetch_empty(
        "POST",
        &format!("{API_BASE}/auth/change-password"),
        Some(&body.to_string()),
    )
    .await
}

/// The signed-in user; 401 when anonymous. Used as the session check.
/// The server returns `{"user": ...}`; the inner profile is returned.
pub async fn get_me() -> Result<UserProfile, ApiError> {
    let response = fetch_json::<UserResponse>("GET", &format!("{API_BASE}/users/me"), None).await?;
    Ok(response.user)
}

/// Save settings (compression preset + per-format settings + language;
/// doc 02 FR-C1/FR-C6, NFR-I2). The server returns `{"user": ...}`;
/// the inner profile is returned.
pub async fn update_me(patch: &SettingsPatch) -> Result<UserProfile, ApiError> {
    let body = serde_json::to_string(patch).map_err(|_| ApiError {
        status: 0,
        code: "generic".to_string(),
    })?;
    let response =
        fetch_json::<UserResponse>("PATCH", &format!("{API_BASE}/users/me"), Some(&body)).await?;
    Ok(response.user)
}

/// Quota summary (doc 02 FR-V4). The server returns
/// `{"quota": {...}}`; the inner summary is returned.
pub async fn get_quota() -> Result<QuotaInfo, ApiError> {
    let response =
        fetch_json::<QuotaResponse>("GET", &format!("{API_BASE}/users/me/quota"), None).await?;
    Ok(response.quota)
}

/// Render one activity event from its template key + params (doc 02
/// FR-L1/NFR-I3). Falls back to the raw event type when no locale key
/// exists for it, so a new event type never renders blank.
///
/// The server's `params` carry `file_name` / `actor_label` (see NEED
/// N9), while the locale templates use `{file}` / `{actor}`: the
/// aliases are filled in here, so the rendered text contains the file
/// name and the username exactly once — the timeline row shows no
/// separate actor/file spans (Abdullah's 2026-12-09 feedback,
/// point 10).
pub fn render_activity_event(event: &ActivityEvent, locale: Locale) -> String {
    let key = event
        .key
        .clone()
        .unwrap_or_else(|| format!("activity.{}", event.event_type));
    let mut params: Vec<(String, String)> = event
        .params
        .as_ref()
        .map(|map| {
            map.iter()
                .map(|(name, value)| {
                    let rendered = match value {
                        serde_json::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    (name.clone(), rendered)
                })
                .collect()
        })
        .unwrap_or_default();
    // Alias the server's param names to the template placeholders.
    if !params.iter().any(|(name, _)| name == "file")
        && let Some((_, file_name)) = params
            .iter()
            .find(|(name, _)| name == "file_name")
            .map(|(name, value)| (name.clone(), value.clone()))
    {
        params.push(("file".to_string(), file_name));
    }
    if !params.iter().any(|(name, _)| name == "actor")
        && let Some((_, actor)) = params
            .iter()
            .find(|(name, _)| name == "actor_label")
            .map(|(name, value)| (name.clone(), value.clone()))
    {
        params.push(("actor".to_string(), actor));
    }
    let refs: Vec<(&str, &str)> = params
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let text = crate::i18n::t_params(&key, locale, &refs);
    if text == key {
        // No locale key for this event type: show the actor (when
        // known), the stable event name and the file snapshot instead
        // of a blank row. Each part appears once; the timeline row
        // adds nothing more.
        let mut parts: Vec<String> = Vec::new();
        if let Some(actor) = &event.actor_label {
            parts.push(actor.clone());
        }
        parts.push(event.event_type.clone());
        if let Some(name) = &event.file_name_snapshot {
            parts.push(name.clone());
        }
        parts.join(" — ")
    } else {
        text
    }
}
