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
    ApiError, FileItem, fetch_response, get_file, list_files, response_header, response_text,
    sleep_ms,
};
use crate::constants::{
    API_BASE, TUS_CHUNK_BYTES, TUS_COMPLETION_POLL_ATTEMPTS, TUS_COMPLETION_POLL_INTERVAL_MS,
    TUS_MAX_ATTEMPTS, TUS_RETRY_BASE_DELAY_MS, TUS_RETRY_MAX_DELAY_MS, TUS_RETRY_MAX_EXPONENT,
};

/// tus protocol version header value.
const TUS_RESUMABLE: &str = "1.0.0";

/// `Content-Type` for tus chunk requests.
const TUS_CONTENT_TYPE: &str = "application/offset+octet-stream";

/// Upload progress state, rendered by [`crate::components::upload_zone`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TusStatus {
    /// Creating the upload session.
    Creating,
    /// Sending chunks.
    Uploading,
    /// A chunk failed; re-reading the offset before retrying.
    Resuming,
    /// Waiting for the server to promote the upload to a file.
    Processing,
    /// Done; the file exists.
    Done,
    /// Failed (the error code is on the upload entry, not here).
    Failed,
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
        if let Ok(session) =
            crate::api::fetch_json::<UploadSession>("GET", &session_url, None).await
        {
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

/// Minimal upload-session shape for the completion poll (ASSUMED).
#[derive(Debug, Clone, serde::Deserialize, Default)]
#[serde(default)]
struct UploadSession {
    id: String,
    status: String,
    file_id: Option<String>,
}

/// Upload `file` with tus, reporting progress (0.0–1.0) and status on the
/// given signals. Returns the promoted [`FileItem`].
///
/// Falls back to nothing: if tus itself is unavailable the caller
/// (upload zone) reports the failure and offers the small-file path for
/// files under the multipart cap. A tus failure is never silently
/// downgraded to a non-resumable upload for a large file (doc 02 FR-F2:
/// a single-request upload MUST NOT be the only path for large files).
pub async fn tus_upload(
    file: &web_sys::File,
    parent_id: Option<&str>,
    progress: RwSignal<f64>,
    status: RwSignal<TusStatus>,
) -> Result<FileItem, ApiError> {
    let size = file.size() as u64;
    let name = file.name();
    status.set(TusStatus::Creating);

    // Creation. Metadata carries the file name and destination folder.
    // Owned header values are bound first so the header list borrows
    // live long enough.
    let size_text = size.to_string();
    let idempotency_key = idempotency_key();
    let metadata = match parent_id {
        Some(parent_id) => format!(
            "filename {},parent_id {}",
            base64_encode(name.as_bytes()),
            base64_encode(parent_id.as_bytes())
        ),
        None => format!("filename {}", base64_encode(name.as_bytes())),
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

    // Offset loop: HEAD to learn the server offset, PATCH one chunk,
    // repeat. A failed PATCH re-HEADs and retries from the true offset.
    let mut offset = head_offset(&upload_url).await?;
    let mut attempts = 0u32;
    status.set(TusStatus::Uploading);
    while offset < size {
        let end = offset.saturating_add(TUS_CHUNK_BYTES as u64).min(size);
        let chunk_result = patch_chunk(file, &upload_url, offset, end).await;
        match chunk_result {
            Ok(new_offset) => {
                offset = new_offset;
                attempts = 0;
                progress.set(offset as f64 / size as f64);
            }
            Err(err) => {
                attempts += 1;
                if attempts >= TUS_MAX_ATTEMPTS {
                    status.set(TusStatus::Failed);
                    let _ = fetch_response("DELETE", &upload_url, &[], None).await;
                    return Err(err);
                }
                status.set(TusStatus::Resuming);
                let delay = TUS_RETRY_BASE_DELAY_MS
                    .saturating_mul(1 << attempts.min(TUS_RETRY_MAX_EXPONENT))
                    .min(TUS_RETRY_MAX_DELAY_MS);
                sleep_ms(delay).await;
                offset = head_offset(&upload_url).await?;
                status.set(TusStatus::Uploading);
            }
        }
    }

    progress.set(1.0);
    status.set(TusStatus::Processing);
    let file = wait_for_file(&upload_id, parent_id, &name, size).await?;
    status.set(TusStatus::Done);
    Ok(file)
}

/// `HEAD` the upload URL and return the server-side offset.
async fn head_offset(upload_url: &str) -> Result<u64, ApiError> {
    let response = fetch_response(
        "HEAD",
        upload_url,
        &[("Tus-Resumable", TUS_RESUMABLE)],
        None,
    )
    .await?;
    if !(200..300).contains(&response.status()) {
        return Err(ApiError {
            status: response.status(),
            code: "generic".to_string(),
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
}
