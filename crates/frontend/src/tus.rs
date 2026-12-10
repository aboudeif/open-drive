//! Minimal tus 1.0.0 client (doc 02 FR-F2 (b), doc 03 §2.7).
//!
//! Implements the core protocol the MVP needs — creation (with the
//! `creation-with-upload` metadata), `PATCH` chunks, `HEAD` resume,
//! termination (`DELETE`) — using plain `web-sys` fetch, so no tus crate
//! is needed in the browser. Chunked `PATCH` with `Upload-Offset` keeps
//! memory constant (doc 02 NFR-P2); a failed chunk re-reads the offset
//! with `HEAD` and retries with backoff, so a killed connection resumes
//! instead of restarting (AC3 at UI scale).
//!
//! Phase 2, item 2.1 (Upload Manager): the driver is controllable —
//! [`TusControl`] carries pause/cancel flags the uploads panel flips,
//! and [`TusDriver`] exposes the live session (id/URL), offset and
//! status as signals the store mirrors into its entries and persists
//! for refresh recovery. [`tus_resume_upload`] resumes an existing
//! session from the server's offset after reconciling it first; it
//! never restarts from byte zero while a valid session exists. A
//! cancelled upload terminates the server session (DELETE), so no
//! orphaned staged upload is left behind.
//!
//! Checksum extension: NOT sent by this client. The browser has no
//! streaming hash available without extra work, and the server verifies
//! integrity end-to-end after promotion (doc 02 NFR-R3). If Stream 3
//! requires a per-chunk checksum, the client must be extended (see
//! NEED N8 in `crates/frontend/README.md`).
//!
//! Upload-metadata keys are ASSUMED (`filename`, `parent_id`; NEED N8).

use leptos::prelude::*;
use wasm_bindgen_futures::JsFuture;

use crate::api::{
    ApiError, FileItem, fetch_json, fetch_response, get_file, list_files, response_header,
    response_text, sleep_ms,
};
use crate::constants::{
    API_BASE, TUS_CHUNK_BYTES, TUS_COMPLETION_POLL_ATTEMPTS, TUS_COMPLETION_POLL_INTERVAL_MS,
    TUS_MAX_ATTEMPTS, TUS_PAUSE_POLL_INTERVAL_MS, TUS_RETRY_BASE_DELAY_MS, TUS_RETRY_MAX_DELAY_MS,
    TUS_RETRY_MAX_EXPONENT,
};

/// tus protocol version header value.
const TUS_RESUMABLE: &str = "1.0.0";

/// `Content-Type` for tus chunk requests.
const TUS_CONTENT_TYPE: &str = "application/offset+octet-stream";

/// Error code for an upload the user cancelled ([`TusControl::cancelled`]).
/// Not a server code: the driver reports it when it aborts on purpose,
/// so the panel can show `Canceled` instead of `Failed`.
pub const TUS_CANCELLED_CODE: &str = "cancelled";

/// Error code the server reports for an expired upload session
/// (HTTP 410, `tus.upload_expired`). Carried through [`ApiError::code`]
/// so the panel can show the expired-session state.
pub const TUS_EXPIRED_CODE: &str = "tus.upload_expired";

/// Upload progress state, rendered by [`crate::components::upload_zone`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TusStatus {
    /// Creating the upload session.
    Creating,
    /// Sending chunks.
    Uploading,
    /// A chunk failed; re-reading the offset before retrying.
    Resuming,
    /// Halted by the user; the server session and offset are kept.
    Paused,
    /// Waiting for the server to promote the upload to a file.
    Processing,
    /// Done; the file exists.
    Done,
    /// Failed (the error code is on the upload entry, not here).
    Failed,
    /// Aborted by the user; the server session was terminated.
    Cancelled,
}

/// Pause/cancel flags for one tus upload, flipped by the uploads panel
/// and read by the driver between chunks. Signals (not atomics) so the
/// panel and the driver share them without extra plumbing; created by
/// the caller inside a reactive owner (the upload zone).
#[derive(Debug, Clone, Copy)]
pub struct TusControl {
    /// When set, the driver stops sending chunks after the current one
    /// finishes and waits until the flag clears.
    pub paused: RwSignal<bool>,
    /// When set, the driver aborts after the current chunk, terminates
    /// the server session, and reports [`TUS_CANCELLED_CODE`].
    pub cancelled: RwSignal<bool>,
}

impl TusControl {
    /// Fresh control, neither paused nor cancelled.
    pub fn new() -> Self {
        Self {
            paused: RwSignal::new(false),
            cancelled: RwSignal::new(false),
        }
    }
}

impl Default for TusControl {
    fn default() -> Self {
        Self::new()
    }
}

/// Live signals for one tus upload, written by the driver and mirrored
/// by the upload store into its entry (and, for the session/offset,
/// persisted for refresh recovery).
#[derive(Debug, Clone, Copy)]
pub struct TusDriver {
    /// 0.0–1.0 from real chunk offsets.
    pub progress: RwSignal<f64>,
    /// Transport status.
    pub status: RwSignal<TusStatus>,
    /// The tus upload id, once the session exists.
    pub upload_id: RwSignal<Option<String>>,
    /// The tus upload URL, once the session exists.
    pub upload_url: RwSignal<Option<String>>,
    /// Bytes the server confirmed, updated after every chunk.
    pub offset: RwSignal<u64>,
    /// Pause/cancel flags.
    pub control: TusControl,
}

impl TusDriver {
    /// Fresh driver with zeroed signals and a fresh [`TusControl`].
    pub fn new() -> Self {
        Self {
            progress: RwSignal::new(0.0),
            status: RwSignal::new(TusStatus::Creating),
            upload_id: RwSignal::new(None),
            upload_url: RwSignal::new(None),
            offset: RwSignal::new(0),
            control: TusControl::new(),
        }
    }
}

impl Default for TusDriver {
    fn default() -> Self {
        Self::new()
    }
}

/// tus `Upload-Metadata` values are base64-encoded.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let first = chunk[0] as u32;
        let second = *chunk.get(1).unwrap_or(&0) as u32;
        let third = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (first << 16) | (second << 8) | third;
        out.push(ALPHABET[(triple >> 18) as usize & 63] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Client-generated idempotency key for upload creation (doc 02 FR-E2).
/// Not a secret: a timestamp plus a random part.
fn idempotency_key() -> String {
    let now = js_sys::Date::now() as u64;
    let random = (js_sys::Math::random() * crate::constants::IDEMPOTENCY_RANDOM_SCALE) as u64;
    format!("{now}-{random}")
}

/// Extract the error code + request id from a failed tus response
/// body: the `{error: {code, request_id}}` envelope first, a flat
/// `{"code": …}` body as fallback (tus error bodies predate the
/// envelope, so both shapes are tolerated).
fn error_from_body(body: &str) -> (String, Option<String>) {
    let value = serde_json::from_str::<serde_json::Value>(body).ok();
    let enveloped = value.as_ref().and_then(|value| value.get("error"));
    let code = enveloped
        .and_then(|error| error.get("code"))
        .or_else(|| value.as_ref().and_then(|value| value.get("code")))
        .and_then(|code| code.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| "generic".to_string());
    let request_id = enveloped
        .and_then(|error| error.get("request_id"))
        .and_then(|id| id.as_str())
        .map(str::to_string);
    (code, request_id)
}

/// Whether this error means the server session is expired (410
/// `tus.upload_expired`). The panel maps it to the expired-session
/// state instead of a generic failure.
pub fn is_session_expired(err: &ApiError) -> bool {
    err.code == TUS_EXPIRED_CODE || err.status == 410
}

/// Whether this error means the server session no longer exists at
/// all (404, or expired): there is nothing to resume, and the panel
/// must say so rather than silently restarting from zero.
pub fn is_session_gone(err: &ApiError) -> bool {
    is_session_expired(err) || err.status == 404 || err.code == "not_found"
}

/// Read the `Upload-Offset` header as a byte offset.
fn upload_offset(response: &web_sys::Response) -> Result<u64, ApiError> {
    response_header(response, "Upload-Offset")
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or(ApiError {
            status: response.status(),
            code: "generic".to_string(),
            request_id: None,
        })
}

/// Poll for the promoted file after the final chunk. Primary path:
/// `GET /api/v1/uploads/{id}` returning `{status, file_id}` (ASSUMED;
/// NEED N8). Fallback: list the destination folder and match by name.
async fn wait_for_file(
    upload_id: &str,
    parent_id: Option<&str>,
    name: &str,
    size: u64,
) -> Result<FileItem, ApiError> {
    for _ in 0..TUS_COMPLETION_POLL_ATTEMPTS {
        // Primary: the upload session reports its file id.
        let session_url = format!("{API_BASE}/uploads/{}", crate::api::url_encode(upload_id));
        if let Ok(session) = fetch_json::<TusSessionInfo>("GET", &session_url, None).await {
            if session.status == "completed"
                && let Some(file_id) = session.file_id
            {
                return get_file(&file_id).await;
            }
            if session.status == "failed" {
                return Err(ApiError {
                    status: 0,
                    code: "generic".to_string(),
                    request_id: None,
                });
            }
        }
        // Fallback: the file may already be listed under its name.
        if let Ok(list) = list_files(parent_id, None, false, None, None, None).await
            && let Some(found) = list
                .items
                .iter()
                .find(|item| item.name == name && item.size_bytes == size)
        {
            return Ok(found.clone());
        }
        sleep_ms(TUS_COMPLETION_POLL_INTERVAL_MS).await;
    }
    Err(ApiError {
        status: 0,
        code: "generic".to_string(),
        request_id: None,
    })
}

/// Upload-session shape from `GET /api/v1/uploads/{id}` (enveloped).
#[derive(Debug, Clone, serde::Deserialize, Default)]
#[serde(default)]
pub struct TusSessionInfo {
    /// The tus upload id.
    pub id: String,
    /// Session status (`created`/`uploading`/`processing`/`completed`/
    /// `failed`/`expired`).
    pub status: String,
    /// The promoted file's id, once the upload completes.
    pub file_id: Option<String>,
    /// Declared total size in bytes.
    pub upload_length: u64,
    /// Bytes the server holds.
    pub upload_offset: u64,
}

/// Reconcile one upload session with the server (`GET` status).
/// Returns the session as the server sees it; a 404/410 surfaces as
/// `not_found` / `tus.upload_expired` (see [`is_session_gone`]).
pub async fn fetch_upload_session(upload_url: &str) -> Result<TusSessionInfo, ApiError> {
    fetch_json::<TusSessionInfo>("GET", upload_url, None).await
}

/// Terminate a tus upload session (`DELETE`, tus termination
/// extension): the server deletes the staging file and the session
/// row. A 404/410 means the session is already gone, which is the
/// outcome cancel wanted anyway, so it counts as success.
pub async fn terminate_upload_session(upload_url: &str) -> Result<(), ApiError> {
    let response = fetch_response(
        "DELETE",
        upload_url,
        &[("Tus-Resumable", TUS_RESUMABLE)],
        None,
    )
    .await?;
    if (200..300).contains(&response.status())
        || response.status() == 404
        || response.status() == 410
    {
        return Ok(());
    }
    let body = response_text(&response).await;
    let (code, request_id) = error_from_body(&body);
    Err(ApiError {
        status: response.status(),
        code,
        request_id,
    })
}

/// Upload `file` with tus, reporting progress (0.0–1.0) and status on
/// the driver's signals. Returns the promoted [`FileItem`].
///
/// Falls back to nothing: if tus itself is unavailable the caller
/// (upload zone) reports the failure and offers the small-file path for
/// files under the multipart cap. A tus failure is never silently
/// downgraded to a non-resumable upload for a large file (doc 02 FR-F2:
/// a single-request upload MUST NOT be the only path for large files).
///
/// Pause: the driver stops after the current chunk and waits while
/// [`TusControl::paused`] is set; resume continues from the same
/// server offset (re-read with `HEAD` on the first chunk after
/// resume). Cancel: the driver aborts, terminates the server session,
/// and reports [`TUS_CANCELLED_CODE`].
///
/// A terminal chunk failure does NOT delete the server session any
/// more: the session stays resumable, so a failed upload can resume
/// from its offset instead of restarting from zero (Phase 2, item
/// 2.1). Cancelling is what terminates a session.
///
/// `relative_path` is the `webkitRelativePath` of a folder upload
/// (FL-35): it travels in the tus metadata so the server recreates
/// the folder tree during finalisation; `None` uploads into
/// `parent_id` directly.
pub async fn tus_upload(
    file: &web_sys::File,
    parent_id: Option<&str>,
    relative_path: Option<&str>,
    driver: &TusDriver,
) -> Result<FileItem, ApiError> {
    let size = file.size() as u64;
    let name = file.name();
    driver.status.set(TusStatus::Creating);

    // Creation. Metadata carries the file name and destination folder.
    // Owned header values are bound first so the header list borrows
    // live long enough.
    let size_text = size.to_string();
    let idempotency_key = idempotency_key();
    let metadata = match (parent_id, relative_path) {
        (Some(parent_id), Some(relative_path)) => format!(
            "filename {},parent_id {},relative_path {}",
            base64_encode(name.as_bytes()),
            base64_encode(parent_id.as_bytes()),
            base64_encode(relative_path.as_bytes())
        ),
        (Some(parent_id), None) => format!(
            "filename {},parent_id {}",
            base64_encode(name.as_bytes()),
            base64_encode(parent_id.as_bytes())
        ),
        (None, Some(relative_path)) => format!(
            "filename {},relative_path {}",
            base64_encode(name.as_bytes()),
            base64_encode(relative_path.as_bytes())
        ),
        (None, None) => format!("filename {}", base64_encode(name.as_bytes())),
    };
    let create_headers: Vec<(&str, &str)> = vec![
        ("Tus-Resumable", TUS_RESUMABLE),
        ("Upload-Length", size_text.as_str()),
        ("Upload-Metadata", metadata.as_str()),
        ("Idempotency-Key", idempotency_key.as_str()),
    ];
    let response = fetch_response(
        "POST",
        &format!("{API_BASE}/uploads"),
        &create_headers,
        None,
    )
    .await?;
    if !(200..300).contains(&response.status()) {
        let body = response_text(&response).await;
        let (code, request_id) = error_from_body(&body);
        return Err(ApiError {
            status: response.status(),
            code,
            request_id,
        });
    }
    let location = response_header(&response, "Location").ok_or(ApiError {
        status: response.status(),
        code: "generic".to_string(),
        request_id: None,
    })?;
    // The upload id is the last path segment of the Location URL.
    let upload_id = location.rsplit('/').next().unwrap_or_default().to_string();
    let upload_url = if location.starts_with('/') {
        location.clone()
    } else {
        format!("{API_BASE}/uploads/{upload_id}")
    };
    driver.upload_id.set(Some(upload_id.clone()));
    driver.upload_url.set(Some(upload_url.clone()));

    upload_from_offset(file, parent_id, &upload_id, &upload_url, driver).await
}

/// Resume an existing tus session with `file` (the same file, matched
/// by the caller against the persisted record). Reconciles with the
/// server FIRST: `HEAD` reads the true offset, and a gone session
/// (404/410) is reported as-is — never restarted from zero silently.
/// When the server already holds every byte, finalization is awaited
/// instead of re-sending anything.
pub async fn tus_resume_upload(
    file: &web_sys::File,
    upload_id: &str,
    upload_url: &str,
    parent_id: Option<&str>,
    driver: &TusDriver,
) -> Result<FileItem, ApiError> {
    let size = file.size() as u64;
    let name = file.name();
    driver.status.set(TusStatus::Resuming);
    driver.upload_id.set(Some(upload_id.to_string()));
    driver.upload_url.set(Some(upload_url.to_string()));
    // Reconcile before sending anything.
    let offset = head_offset(upload_url).await?;
    if offset >= size {
        // Every byte is already on the server (e.g. the final PATCH
        // landed and the page died before the client saw it): wait
        // for promotion instead of sending a duplicate chunk.
        driver.progress.set(1.0);
        driver.offset.set(size);
        driver.status.set(TusStatus::Processing);
        let file = wait_for_file(upload_id, parent_id, &name, size).await?;
        driver.status.set(TusStatus::Done);
        return Ok(file);
    }
    driver.offset.set(offset);
    driver.progress.set(offset as f64 / size as f64);
    upload_from_offset(file, parent_id, upload_id, upload_url, driver).await
}

/// Chunk loop shared by [`tus_upload`] (fresh session, offset 0) and
/// [`tus_resume_upload`] (reconciled offset): `HEAD` to learn the
/// server offset, `PATCH` one chunk, repeat. A failed `PATCH` re-HEADs
/// and retries from the true offset. Pause halts the loop between
/// chunks; cancel terminates the session and reports
/// [`TUS_CANCELLED_CODE`].
async fn upload_from_offset(
    file: &web_sys::File,
    parent_id: Option<&str>,
    upload_id: &str,
    upload_url: &str,
    driver: &TusDriver,
) -> Result<FileItem, ApiError> {
    let size = file.size() as u64;
    let name = file.name();
    let mut offset = head_offset(upload_url).await?;
    driver.offset.set(offset);
    if size > 0 {
        driver.progress.set(offset as f64 / size as f64);
    }
    let mut attempts = 0u32;
    driver.status.set(TusStatus::Uploading);
    while offset < size {
        // Pause: wait here (the current chunk, if any, already
        // finished) until the user resumes or cancels.
        while driver.control.paused.get_untracked() {
            if driver.control.cancelled.get_untracked() {
                return cancel_upload(upload_url, driver).await;
            }
            driver.status.set(TusStatus::Paused);
            sleep_ms(TUS_PAUSE_POLL_INTERVAL_MS).await;
        }
        if driver.control.cancelled.get_untracked() {
            return cancel_upload(upload_url, driver).await;
        }
        driver.status.set(TusStatus::Uploading);
        let end = offset.saturating_add(TUS_CHUNK_BYTES as u64).min(size);
        let chunk_result = patch_chunk(file, upload_url, offset, end).await;
        match chunk_result {
            Ok(new_offset) => {
                offset = new_offset;
                attempts = 0;
                driver.offset.set(offset);
                driver.progress.set(offset as f64 / size as f64);
            }
            Err(err) => {
                // A cancel that landed mid-chunk surfaces as a failed
                // PATCH; treat the flag as authoritative.
                if driver.control.cancelled.get_untracked() {
                    return cancel_upload(upload_url, driver).await;
                }
                attempts += 1;
                if attempts >= TUS_MAX_ATTEMPTS {
                    driver.status.set(TusStatus::Failed);
                    return Err(err);
                }
                driver.status.set(TusStatus::Resuming);
                let delay = TUS_RETRY_BASE_DELAY_MS
                    .saturating_mul(1 << attempts.min(TUS_RETRY_MAX_EXPONENT))
                    .min(TUS_RETRY_MAX_DELAY_MS);
                sleep_ms(delay).await;
                offset = head_offset(upload_url).await?;
                driver.offset.set(offset);
                driver.status.set(TusStatus::Uploading);
            }
        }
    }

    driver.progress.set(1.0);
    driver.offset.set(size);
    driver.status.set(TusStatus::Processing);
    let file = wait_for_file(upload_id, parent_id, &name, size).await?;
    driver.status.set(TusStatus::Done);
    Ok(file)
}

/// Cancel the in-flight upload: terminate the server session (best
/// effort — a session the server already dropped is gone either way)
/// and report the cancel code.
async fn cancel_upload(upload_url: &str, driver: &TusDriver) -> Result<FileItem, ApiError> {
    driver.status.set(TusStatus::Cancelled);
    let _ = terminate_upload_session(upload_url).await;
    Err(ApiError {
        status: 0,
        code: TUS_CANCELLED_CODE.to_string(),
        request_id: None,
    })
}

/// `HEAD` the upload URL and return the server-side offset. A 410
/// reports `tus.upload_expired` and a 404 reports `not_found` (the
/// response body is empty on `HEAD`, so the code comes from the
/// status, not the body).
async fn head_offset(upload_url: &str) -> Result<u64, ApiError> {
    let response = fetch_response(
        "HEAD",
        upload_url,
        &[("Tus-Resumable", TUS_RESUMABLE)],
        None,
    )
    .await?;
    if !(200..300).contains(&response.status()) {
        let code = match response.status() {
            410 => TUS_EXPIRED_CODE.to_string(),
            404 => "not_found".to_string(),
            _ => error_from_body(&response_text(&response).await).0,
        };
        return Err(ApiError {
            status: response.status(),
            code,
            request_id: None,
        });
    }
    upload_offset(&response)
}

/// `PATCH` one chunk `[start, end)` and return the new server offset.
async fn patch_chunk(
    file: &web_sys::File,
    upload_url: &str,
    start: u64,
    end: u64,
) -> Result<u64, ApiError> {
    let blob = file
        .slice_with_f64_and_f64(start as f64, end as f64)
        .map_err(|_| ApiError::network())?;
    let buffer = JsFuture::from(blob.array_buffer())
        .await
        .map_err(|_| ApiError::network())?;
    let bytes = js_sys::Uint8Array::new(&buffer);
    let body: wasm_bindgen::JsValue = bytes.into();
    let offset_header = start.to_string();
    let response = fetch_response(
        "PATCH",
        upload_url,
        &[
            ("Tus-Resumable", TUS_RESUMABLE),
            ("Upload-Offset", &offset_header),
            ("Content-Type", TUS_CONTENT_TYPE),
        ],
        Some(body),
    )
    .await?;
    if response.status() == 409 {
        // Offset mismatch: the caller re-HEADs and retries (FR-E2).
        return Err(ApiError {
            status: 409,
            code: "offset_mismatch".to_string(),
            request_id: None,
        });
    }
    if !(200..300).contains(&response.status()) {
        let body_text = response_text(&response).await;
        let (code, request_id) = error_from_body(&body_text);
        return Err(ApiError {
            status: response.status(),
            code,
            request_id,
        });
    }
    upload_offset(&response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encodes_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"hello.txt"), "aGVsbG8udHh0");
    }

    #[test]
    fn session_gone_covers_expired_and_missing_but_not_other_errors() {
        let expired = ApiError {
            status: 410,
            code: TUS_EXPIRED_CODE.to_string(),
            request_id: None,
        };
        assert!(is_session_expired(&expired));
        assert!(is_session_gone(&expired));
        let missing = ApiError {
            status: 404,
            code: "not_found".to_string(),
            request_id: None,
        };
        assert!(!is_session_expired(&missing));
        assert!(is_session_gone(&missing));
        let network = ApiError::network();
        assert!(!is_session_expired(&network));
        assert!(!is_session_gone(&network));
        let generic = ApiError {
            status: 500,
            code: "generic".to_string(),
            request_id: None,
        };
        assert!(!is_session_gone(&generic));
    }
}
