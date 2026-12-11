//! tus 1.0.0 resumable uploads, hand-rolled (doc 03 §2.7, §6 step 3.4;
//! doc 02 FR-F2, FR-F3, FR-E2, NFR-R3).
//!
//! # Why hand-rolled (source review, 2026-12-08)
//! `tus-axum` 0.1.0 / `tus-protocol` 0.1.0 (both published 2026-07-14,
//! single release day, ~1,200 / ~1,600 total crates.io downloads, MIT OR
//! Apache-2.0, repo `sagikazarmark/tus-rs`) were reviewed on docs.rs and
//! crates.io. The crates are real and axum 0.8-compatible, but they own
//! their own upload state and storage backends (`state-file` /
//! `storage-file`), separate from Open Drive's `uploads` table —
//! adopting them would mean two sources of truth for upload state, no
//! per-user ownership, folder, idempotency key, audit event or promotion
//! hook, and a checksum feature that pulls `md5`/`sha1` dependencies.
//! The tus core surface is small (POST/HEAD/PATCH/DELETE/OPTIONS +
//! offset bookkeeping + metadata parsing + per-chunk SHA-256), so the
//! protocol is implemented here against the existing `uploads` table
//! (single source of truth), with staging files under the configured
//! staging directory and promotion into content-addressed storage only
//! on completion ([`super::files::finalize_upload`]).
//!
//! Extensions implemented: creation, creation-with-upload, termination,
//! expiration, checksum (SHA-256 only — the `Upload-Checksum` value is
//! `<sha256> <base64>`; other algorithms are rejected). Concatenation
//! and creation-defer-length are deferred per doc 03 §2.7. tus
//! guarantees ordering, not integrity: the end-to-end check is the
//! SHA-256 in `Upload-Metadata` (`sha256` = hex digest), verified at
//! completion, plus the BLAKE3 content address recomputed over the
//! staged bytes.
//!
//! Concurrency: PATCH appends are serialised per upload id by an
//! in-process lock ([`lock_upload`]) and the offset update is a
//! conditional `UPDATE ... WHERE upload_offset = ?`, so a stale offset
//! can never commit (409, `offset_mismatch`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::calendar::civil_from_days;
use crate::config::{
    Config, IO_CHUNK_SIZE_BYTES, MILLIS_PER_SECOND, SECS_PER_DAY, SECS_PER_HOUR, SECS_PER_MINUTE,
    TUS_LOCK_POLL_MS, TUS_METADATA_MAX_CHARS,
};
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::jobs::JobQueue;
use crate::storage::BlobStore;
use crate::types::Id;

use super::files::{CompletedUpload, finalize_upload, validate_name};
use super::versions::check_quota;
use super::{Actor, RequestMeta};

/// The tus protocol version this server speaks.
pub const TUS_VERSION: &str = "1.0.0";
/// Extensions advertised in `Tus-Extension` (creation, creation-with-
/// upload, termination, expiration, checksum).
pub const TUS_EXTENSIONS: &str = "creation,creation-with-upload,termination,expiration,checksum";
/// Checksum algorithms advertised in `Tus-Checksum-Algorithm` (SHA-256
/// only; see the module docs).
pub const TUS_CHECKSUM_ALGORITHM: &str = "sha256";

/// Metadata key carrying the client-supplied file name.
const METADATA_FILENAME_KEY: &str = "filename";
/// Metadata key carrying the expected end-to-end SHA-256 hex digest.
const METADATA_SHA256_KEY: &str = "sha256";
/// Metadata key carrying the destination folder id (NEED N8: the web
/// UI's tus client sends the chosen folder this way).
const METADATA_PARENT_ID_KEY: &str = "parent_id";
/// Metadata key carrying the file's path relative to the picked folder
/// (FL-35: `webkitRelativePath`); the folder chain is created at
/// completion. Absent for plain file uploads.
const METADATA_RELATIVE_PATH_KEY: &str = "relative_path";
/// Length in bytes of a SHA-256 hex digest.
const SHA256_HEX_LEN: usize = 64;

/// One tus upload session, as stored in the `uploads` table.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UploadSession {
    pub id: String,
    pub owner_id: String,
    pub folder_id: Option<String>,
    pub filename: String,
    pub upload_length: i64,
    pub upload_offset: i64,
    pub metadata: String,
    pub status: String,
    /// The promoted file's id, once the upload completes (`NULL` until
    /// then; migration `0019_uploads_file_id`).
    pub file_id: Option<String>,
    pub staging_path: String,
    pub idempotency_key: Option<String>,
    pub expires_at: i64,
    pub created_at: i64,
}

impl UploadSession {
    /// Whether the session is still writable (`created`/`uploading`).
    pub fn is_active(&self) -> bool {
        self.status == "created" || self.status == "uploading"
    }

    /// Whether the session has finished (`completed`).
    pub fn is_completed(&self) -> bool {
        self.status == "completed"
    }

    /// Parsed metadata, for the HEAD response and completion.
    pub fn parsed_metadata(&self) -> AppResult<TusMetadata> {
        TusMetadata::from_json(&self.metadata)
    }
}

/// Parsed `Upload-Metadata`: `key base64value` pairs. Values are kept
/// as the raw strings the client sent (so HEAD can echo them back
/// verbatim) and decoded on demand — except the `sha256` key, whose
/// value is a raw hex digest, not a base64 value (see [`Self::sha256_hex`]).
#[derive(Debug, Clone, Default)]
pub struct TusMetadata {
    entries: Vec<(String, String)>,
}

impl TusMetadata {
    /// Parse an `Upload-Metadata` header value. Duplicate keys, a key
    /// containing a space or comma, or a non-base64 value is a validation
    /// error. `None` (header absent) is empty metadata. The `sha256`
    /// key is exempt from the base64 check: its value is a raw hex
    /// digest, not a base64 value, and a short malformed digest such as
    /// `zz` must reach [`Self::sha256_hex`] (which rejects it) rather
    /// than failing parse.
    pub fn parse(header: Option<&str>) -> AppResult<Self> {
        let Some(header) = header else {
            return Ok(Self::default());
        };
        if header.len() > TUS_METADATA_MAX_CHARS {
            return Err(AppError::validation_failed("tus.metadata_too_large"));
        }
        let mut entries: Vec<(String, String)> = Vec::new();
        if header.trim().is_empty() {
            return Ok(Self { entries });
        }
        for pair in header.split(',') {
            let pair = pair.trim();
            if pair.is_empty() {
                return Err(AppError::validation_failed("tus.invalid_metadata"));
            }
            let (key, value) = match pair.split_once(' ') {
                Some((key, value)) => (key.trim(), value.trim()),
                // A key with no value is legal; the value is empty.
                None => (pair, ""),
            };
            if key.is_empty() || key.contains(' ') || key.contains(',') {
                return Err(AppError::validation_failed("tus.invalid_metadata"));
            }
            if entries.iter().any(|(existing, _)| existing == key) {
                return Err(AppError::validation_failed("tus.invalid_metadata"));
            }
            if !value.is_empty() && key != METADATA_SHA256_KEY {
                base64::engine::general_purpose::STANDARD
                    .decode(value)
                    .map_err(|_| AppError::validation_failed("tus.invalid_metadata"))?;
            }
            entries.push((key.to_string(), value.to_string()));
        }
        Ok(Self { entries })
    }

    /// Rebuild from the JSON stored in the `uploads` table
    /// (`{"key": "base64value"}`).
    pub fn from_json(raw: &str) -> AppResult<Self> {
        let map: HashMap<String, String> = serde_json::from_str(raw)
            .map_err(|_| AppError::validation_failed("tus.invalid_metadata"))?;
        let mut entries: Vec<(String, String)> = map.into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(Self { entries })
    }

    /// Serialise for the `uploads` table.
    pub fn to_json(&self) -> String {
        let map: HashMap<&str, &str> = self
            .entries
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string())
    }

    /// Rebuild the header value (for HEAD responses).
    pub fn to_header(&self) -> String {
        self.entries
            .iter()
            .map(|(key, value)| {
                if value.is_empty() {
                    key.clone()
                } else {
                    format!("{key} {value}")
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Raw decoded bytes for `key`, if present.
    pub fn get_bytes(&self, key: &str) -> Option<Vec<u8>> {
        let value = self.entries.iter().find(|(k, _)| k == key)?.1.clone();
        if value.is_empty() {
            return Some(Vec::new());
        }
        base64::engine::general_purpose::STANDARD.decode(value).ok()
    }

    /// UTF-8 string value for `key`, if present and valid UTF-8.
    pub fn get_string(&self, key: &str) -> Option<String> {
        let bytes = self.get_bytes(key)?;
        String::from_utf8(bytes).ok()
    }

    /// Raw stored value for `key` (the string as sent), if present.
    /// Unlike [`Self::get_string`], this does not base64-decode: the
    /// `sha256` key carries a raw hex digest, not a base64 value.
    pub fn get_raw(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.as_str())
    }

    /// The `filename` metadata value, if present.
    pub fn filename(&self) -> Option<String> {
        self.get_string(METADATA_FILENAME_KEY)
    }

    /// The `sha256` metadata value (expected end-to-end hex digest), if
    /// present and well-formed.
    ///
    /// The value is the hex digest itself, not base64 of it: a 64-char
    /// hex string is valid base64 alphabet, so decoding it first would
    /// mangle it (64 hex chars decode to 48 bytes and fail the length
    /// check). Validated against the raw stored value; `None` when
    /// absent or malformed.
    pub fn sha256_hex(&self) -> Option<String> {
        let value = self.get_raw(METADATA_SHA256_KEY)?;
        if value.len() == SHA256_HEX_LEN && value.chars().all(|c| c.is_ascii_hexdigit()) {
            Some(value.to_lowercase())
        } else {
            None
        }
    }
}

/// Create an upload session (tus creation extension). Returns the session
/// and whether it is newly created (`false` when an idempotency key
/// replayed an earlier creation, FR-E2). A declared length above the
/// configured tus maximum is a 413. The durable `File` does not exist
/// until completion.
pub async fn create_upload(
    db: &Db,
    config: &Config,
    actor: &Actor,
    folder_id: Option<String>,
    upload_length: u64,
    metadata: TusMetadata,
    idempotency_key: Option<String>,
) -> AppResult<(UploadSession, bool)> {
    if upload_length > config.tus_max_upload_bytes {
        return Err(AppError::PayloadTooLarge);
    }
    let filename = metadata
        .filename()
        .ok_or_else(|| AppError::validation_failed("tus.missing_filename"))?;
    validate_name(&filename)?;
    // A present-but-malformed sha256 is rejected: presence is judged
    // on the raw value, since `sha256_hex` validates the raw hex
    // digest (a malformed value such as `zz` decodes to nothing, so
    // `get_string` would miss it and the upload would silently skip
    // the integrity check).
    if metadata.sha256_hex().is_none() && metadata.get_raw(METADATA_SHA256_KEY).is_some() {
        return Err(AppError::validation_failed("tus.invalid_metadata"));
    }
    // Destination folder: the `folder_id` argument (the `?folder_id=`
    // query parameter) wins; the `parent_id` Upload-Metadata key is the
    // web UI's way of saying the same thing (NEED N8) and is honoured
    // when no query parameter is given. The upload JWT's folder binding
    // is applied by the route layer before this call, as `folder_id`
    // (see `routes::tus`).
    let folder_id = folder_id.or_else(|| metadata.get_string(METADATA_PARENT_ID_KEY));
    // The effective owner of the future file: the destination folder's
    // owner (FL-21), or the uploader for root uploads. Quota is
    // per-owner, so creation-time enforcement uses this owner.
    let mut owner_id = actor.user_id.clone();
    if let Some(folder) = &folder_id {
        // A grantee with an editor grant on the folder may upload
        // into it (FL-21); a viewer may not. The upload itself is
        // finalised by `finalize_upload`, which owns the file as the
        // folder's owner.
        let folder = super::files::get_folder_readable(db, actor, folder).await?;
        if folder.is_deleted {
            return Err(AppError::NotFound);
        }
        super::grants::require_edit(db, actor, "folder", &folder.id, &folder.owner_id).await?;
        owner_id = folder.owner_id.clone();
    }
    if let Some(key) = &idempotency_key {
        let existing: Option<UploadSession> = sqlx::query_as(
            "SELECT * FROM uploads WHERE owner_id = ? AND idempotency_key = ? \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&actor.user_id)
        .bind(key)
        .fetch_optional(db.pool())
        .await?;
        if let Some(session) = existing {
            return Ok((session, false));
        }
    }
    // Quota at creation (FL-57): reject before any bytes are staged
    // when the DECLARED length alone would exceed the effective cap
    // (`storage.quota_exceeded`, 413). A replayed idempotency key
    // above returns before this check — the upload already exists, so
    // no new bytes are committed. Finalisation re-checks with the
    // actual size.
    check_quota(db, &owner_id, upload_length, config.default_quota_bytes).await?;
    let now_ms = now_epoch_ms();
    let id = Id::new().to_string();
    let staging_path = staging_path_for(&config.staging_dir, &id);
    if let Some(parent) = staging_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // Pre-create the empty staging file so a HEAD before any PATCH sees
    // a real (zero-length) file, and a stray PATCH cannot race creation.
    tokio::fs::File::create(&staging_path).await?;
    let expires_at = now_ms + (config.tus_upload_expiry_secs as i64) * MILLIS_PER_SECOND;
    sqlx::query(
        "INSERT INTO uploads (id, owner_id, folder_id, filename, upload_length, upload_offset, \
         metadata, status, staging_path, idempotency_key, expires_at, created_at) \
         VALUES (?, ?, ?, ?, ?, 0, ?, 'created', ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&actor.user_id)
    .bind(&folder_id)
    .bind(&filename)
    .bind(i64::try_from(upload_length).unwrap_or(i64::MAX))
    .bind(metadata.to_json())
    .bind(staging_path.to_string_lossy().to_string())
    .bind(&idempotency_key)
    .bind(expires_at)
    .bind(now_ms)
    .execute(db.pool())
    .await?;
    Ok((
        UploadSession {
            id,
            owner_id: actor.user_id.clone(),
            folder_id,
            filename,
            upload_length: i64::try_from(upload_length).unwrap_or(i64::MAX),
            upload_offset: 0,
            metadata: metadata.to_json(),
            status: "created".to_string(),
            file_id: None,
            staging_path: staging_path.to_string_lossy().to_string(),
            idempotency_key,
            expires_at,
            created_at: now_ms,
        },
        true,
    ))
}

/// Weekday index of 1970-01-01 (Thursday, with Sunday = 0).
const UNIX_EPOCH_WEEKDAY: i64 = 4;

/// Staging path for an upload id. The id is server-generated (never
/// client input), so the path cannot escape the staging directory.
fn staging_path_for(staging_dir: &Path, upload_id: &str) -> PathBuf {
    staging_dir.join(format!("{upload_id}.part"))
}

/// Load a session for `actor`. Missing rows and other owners' rows are
/// `NotFound` (no existence oracle). An expired session is marked
/// `expired` and reported as `validation_failed("tus.upload_expired")`
/// — the route layer maps that detail to 410 Gone. A failed session is
/// `NotFound` (it no longer exists as a resumable resource).
pub async fn get_upload(db: &Db, actor: &Actor, upload_id: &str) -> AppResult<UploadSession> {
    let session: Option<UploadSession> =
        sqlx::query_as("SELECT * FROM uploads WHERE id = ? AND owner_id = ?")
            .bind(upload_id)
            .bind(&actor.user_id)
            .fetch_optional(db.pool())
            .await?;
    let session = session.ok_or(AppError::NotFound)?;
    if session.status == "failed" {
        return Err(AppError::NotFound);
    }
    if (session.status == "created" || session.status == "uploading")
        && session.expires_at <= now_epoch_ms()
    {
        mark_expired(db, &session.id).await?;
        return Err(AppError::validation_failed("tus.upload_expired"));
    }
    if session.status == "expired" {
        return Err(AppError::validation_failed("tus.upload_expired"));
    }
    Ok(session)
}

/// Mark a session `expired` (best effort; the caller's error stands
/// regardless of whether the update lands).
async fn mark_expired(db: &Db, upload_id: &str) -> AppResult<()> {
    let _ = sqlx::query("UPDATE uploads SET status = 'expired' WHERE id = ?")
        .bind(upload_id)
        .execute(db.pool())
        .await;
    Ok(())
}

/// Outcome of one PATCH: the new offset, and — when the upload just
/// completed — the promoted file.
#[derive(Debug)]
pub struct AppendOutcome {
    pub new_offset: u64,
    pub completed: Option<CompletedUpload>,
}

/// Per-chunk checksum supplied via `Upload-Checksum`: `(algorithm,
/// base64_digest)`. Only `sha256` is accepted.
pub type ChunkChecksum = (String, String);

/// Append one PATCH body at `expected_offset` (tus core + checksum
/// extension). The offset must match the server's offset exactly, else
/// 409 (`offset_mismatch`). A body that would pass the declared length
/// is a 413 and nothing is kept. A chunk checksum mismatch is
/// `validation_failed("tus.checksum_mismatch")` — the route layer maps
/// it to 460 — and the chunk bytes are truncated back off the staging
/// file, so the offset does not move. When the offset reaches the
/// declared length the upload is promoted ([`finalize_upload`]) and the
/// session becomes `completed`. A PATCH retried after completion
/// replays the original outcome (same file id, no second version or
/// event); a PATCH racing an in-flight finalize answers 409
/// (`offset_mismatch`) so the client re-HEADs and retries.
/// Parameters for [`append_chunk`] that identify the caller and the
/// chunk, grouped into one struct so the function stays within the
/// argument-count lint. The database, blob store, job queue and body
/// stay separate parameters.
pub struct AppendChunkParams<'a> {
    pub actor: &'a Actor,
    pub meta: &'a RequestMeta,
    pub upload_id: &'a str,
    pub expected_offset: u64,
    pub checksum: Option<ChunkChecksum>,
    /// Deployment default storage quota (FL-57): the finalisation-time
    /// quota check uses this when the owner has no per-user override.
    pub default_quota_bytes: u64,
}

pub async fn append_chunk<R>(
    db: &Db,
    blobs: &impl BlobStore,
    jobs: &JobQueue,
    params: AppendChunkParams<'_>,
    mut body: R,
) -> AppResult<AppendOutcome>
where
    R: AsyncRead + Unpin,
{
    let AppendChunkParams {
        actor,
        meta,
        upload_id,
        expected_offset,
        checksum,
        default_quota_bytes,
    } = params;
    let _guard = lock_upload(upload_id).await;
    let session = get_upload(db, actor, upload_id).await?;
    if session.is_completed() {
        // Idempotent replay (review-fix item 4a): the final PATCH
        // already landed and its response was lost, or the client
        // retried. Answer success with the original outcome — the
        // same `file_id` — instead of re-finalizing (which would
        // create a second version row and a second `file.uploaded`
        // event) or answering `Conflict`.
        return replay_finalize_outcome(db, &session).await;
    }
    if session.status == "processing" {
        // A finalize is in flight on another attempt: the client
        // re-HEADs and retries once it lands (rather than `NotFound`,
        // which would tell the client the upload vanished).
        return Err(AppError::OffsetMismatch);
    }
    if !session.is_active() {
        return Err(AppError::NotFound);
    }
    let offset = u64::try_from(session.upload_offset).unwrap_or(0);
    if expected_offset != offset {
        return Err(AppError::OffsetMismatch);
    }
    let length = u64::try_from(session.upload_length).unwrap_or(0);
    if offset >= length {
        return Err(AppError::Conflict);
    }
    let remaining = length - offset;
    if let Some((algorithm, _)) = &checksum
        && algorithm != TUS_CHECKSUM_ALGORITHM
    {
        return Err(AppError::validation_failed("tus.unsupported_checksum"));
    }
    let staging_path = PathBuf::from(&session.staging_path);
    // Never truncate: a resumed PATCH re-opens the same staging file
    // at a non-zero offset, and the bytes written by earlier chunks
    // must survive (the seek below positions the write cursor).
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&staging_path)
        .await?;
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    let mut hasher = checksum.as_ref().map(|_| sha2::Sha256::new());
    use sha2::Digest;
    let mut buffer = vec![0u8; IO_CHUNK_SIZE_BYTES];
    let mut written: u64 = 0;
    loop {
        let read = body.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        if written + (read as u64) > remaining {
            // The chunk overruns the declared length: truncate back to
            // the pre-PATCH offset and keep nothing of this PATCH.
            drop(file);
            truncate_staging(&staging_path, offset).await?;
            return Err(AppError::PayloadTooLarge);
        }
        file.write_all(&buffer[..read]).await?;
        if let Some(hasher) = hasher.as_mut() {
            hasher.update(&buffer[..read]);
        }
        written += read as u64;
    }
    file.sync_all().await?;
    drop(file);
    if let Some((_, expected_b64)) = &checksum {
        let digest = hasher
            .map(|hasher| hasher.finalize().to_vec())
            .unwrap_or_default();
        let actual_b64 = base64::engine::general_purpose::STANDARD.encode(digest);
        if actual_b64 != *expected_b64 {
            truncate_staging(&staging_path, offset).await?;
            return Err(AppError::validation_failed("tus.checksum_mismatch"));
        }
    }
    let new_offset = offset + written;
    let changed = sqlx::query(
        "UPDATE uploads SET upload_offset = ?, status = 'uploading' \
         WHERE id = ? AND upload_offset = ?",
    )
    .bind(i64::try_from(new_offset).unwrap_or(i64::MAX))
    .bind(upload_id)
    .bind(i64::try_from(offset).unwrap_or(0))
    .execute(db.pool())
    .await?
    .rows_affected();
    if changed == 0 {
        // A concurrent PATCH won the offset race; this chunk's bytes sit
        // past the committed offset and are truncated by the next PATCH's
        // seek — report the mismatch so the client re-reads the offset.
        truncate_staging(&staging_path, offset).await?;
        return Err(AppError::OffsetMismatch);
    }
    if new_offset < length {
        return Ok(AppendOutcome {
            new_offset,
            completed: None,
        });
    }
    // Upload complete: promote into content-addressed storage. The
    // transition to `processing` is compare-and-swap on the previous
    // status: a second attempt racing this one (another node — the
    // in-process lock above serialises PATCHes on one node only) must
    // never re-run `finalize_upload`.
    let claimed = sqlx::query(
        "UPDATE uploads SET status = 'processing' WHERE id = ? AND status = 'uploading'",
    )
    .bind(upload_id)
    .execute(db.pool())
    .await?
    .rows_affected();
    if claimed == 0 {
        // Lost the race: replay the winner's outcome (completed) or
        // ask the client to retry (still processing).
        let session = get_upload(db, actor, upload_id).await?;
        return replay_finalize_outcome(db, &session).await;
    }
    let session = get_upload(db, actor, upload_id).await?;
    let metadata = session.parsed_metadata()?;
    // FL-35: a folder upload resolves (creating as needed) the folder
    // chain from the relative path before finalisation.
    let folder_id = match metadata.get_string(METADATA_RELATIVE_PATH_KEY).as_deref() {
        Some(path) if !path.is_empty() => {
            super::files::ensure_upload_path_folders(
                db,
                actor,
                meta,
                session.folder_id.as_deref(),
                path,
            )
            .await?
        }
        _ => session.folder_id.clone(),
    };
    let completed = match finalize_upload(
        db,
        blobs,
        jobs,
        actor,
        meta,
        folder_id.as_deref(),
        &session.filename,
        &staging_path,
        length,
        metadata.sha256_hex().as_deref(),
        default_quota_bytes,
    )
    .await
    {
        Ok(completed) => completed,
        Err(err) => {
            let _ = sqlx::query("UPDATE uploads SET status = 'failed' WHERE id = ?")
                .bind(upload_id)
                .execute(db.pool())
                .await;
            return Err(err);
        }
    };
    sqlx::query("UPDATE uploads SET status = 'completed', file_id = ? WHERE id = ?")
        .bind(&completed.file_id)
        .bind(upload_id)
        .execute(db.pool())
        .await?;
    Ok(AppendOutcome {
        new_offset,
        completed: Some(completed),
    })
}

/// Outcome of a final PATCH that did not win the finalize claim
/// (review-fix item 4a). A completed session replays its original
/// outcome — the promoted file's current version — so the retry
/// answers success with the same `file_id` and logs nothing new. A
/// session still in `processing` answers `OffsetMismatch`, so the
/// client re-HEADs and retries after the in-flight finalize lands.
/// Any other state is a plain `NotFound` (the session is gone or
/// unusable).
async fn replay_finalize_outcome(db: &Db, session: &UploadSession) -> AppResult<AppendOutcome> {
    if session.status == "processing" {
        return Err(AppError::OffsetMismatch);
    }
    let Some(file_id) = session
        .file_id
        .as_deref()
        .filter(|_| session.is_completed())
    else {
        return Err(AppError::NotFound);
    };
    #[derive(Debug, sqlx::FromRow)]
    struct VersionRow {
        id: String,
        blob_hash: String,
        size_bytes: i64,
    }
    let version: Option<VersionRow> = sqlx::query_as(
        "SELECT v.id, v.blob_hash, v.size_bytes FROM files f \
         JOIN versions v ON v.id = f.current_version_id WHERE f.id = ?",
    )
    .bind(file_id)
    .fetch_optional(db.pool())
    .await?;
    let Some(version) = version else {
        // The promoted file is gone (permanently deleted after the
        // upload completed): there is no outcome left to replay.
        return Err(AppError::NotFound);
    };
    Ok(AppendOutcome {
        new_offset: u64::try_from(session.upload_length).unwrap_or(0),
        completed: Some(CompletedUpload {
            file_id: file_id.to_string(),
            version_id: version.id,
            blob_hash: version.blob_hash,
            size_bytes: u64::try_from(version.size_bytes).unwrap_or(0),
            // A replay reports the promotion as already done; the
            // dedup/new-file flags described the original attempt
            // and are not recomputed here (only `file_id` is
            // consumed downstream, by `routes::tus`).
            is_new_file: false,
            deduped: false,
        }),
    })
}

/// Truncate a staging file back to `len` bytes (rollback for a rejected
/// PATCH). Failures are swallowed: the offset row is the source of
/// truth, and the next PATCH seeks to it before writing.
async fn truncate_staging(path: &Path, len: u64) -> AppResult<()> {
    if let Ok(file) = tokio::fs::OpenOptions::new().write(true).open(path).await {
        let _ = file.set_len(len).await;
    }
    Ok(())
}

/// Terminate an upload (tus termination extension): delete the staging
/// file and the session row. `NotFound` when the upload does not exist.
///
/// Termination is idempotent over the session's end states: an expired
/// or failed session is already unusable, so terminating it still
/// removes its staging file and row and answers success instead of
/// surfacing the expiry as an error (Phase 2, item 2.1: cancelling an
/// upload whose session already expired must clean up, not fail). The
/// promoted file record of a completed session is untouched — only
/// the session row (and its staging file, already removed by
/// finalization) goes away.
pub async fn terminate_upload(db: &Db, actor: &Actor, upload_id: &str) -> AppResult<()> {
    let session: Option<UploadSession> =
        sqlx::query_as("SELECT * FROM uploads WHERE id = ? AND owner_id = ?")
            .bind(upload_id)
            .bind(&actor.user_id)
            .fetch_optional(db.pool())
            .await?;
    let session = session.ok_or(AppError::NotFound)?;
    let _ = tokio::fs::remove_file(&session.staging_path).await;
    sqlx::query("DELETE FROM uploads WHERE id = ?")
        .bind(upload_id)
        .execute(db.pool())
        .await?;
    Ok(())
}

/// Sweep expired sessions (tus expiration extension): mark sessions
/// past `expires_at` as `expired` and delete their staging files.
/// Returns the number swept. The job worker (Stream 6) calls this on a
/// schedule; `get_upload` also expires lazily, so a missed sweep can
/// never resurrect an expired upload.
pub async fn expire_uploads(db: &Db, now_ms: i64) -> AppResult<u64> {
    let stale: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, staging_path FROM uploads \
         WHERE status IN ('created', 'uploading') AND expires_at < ?",
    )
    .bind(now_ms)
    .fetch_all(db.pool())
    .await?;
    let count = stale.len() as u64;
    for (id, staging_path) in stale {
        let _ = tokio::fs::remove_file(&staging_path).await;
        sqlx::query("UPDATE uploads SET status = 'expired' WHERE id = ?")
            .bind(&id)
            .execute(db.pool())
            .await?;
    }
    Ok(count)
}

/// Format an epoch-millisecond timestamp as an IMF-fixdate HTTP date
/// (`Sun, 06 Nov 1994 08:49:37 GMT`), for `Upload-Expires`. Implemented
/// without a date crate (no date dependency in the workspace): the civil
/// conversion is Howard Hinnant's days-from-civil algorithm, verified
/// against `date -u` for the epoch and 2025-12-08.
pub fn format_http_date(epoch_ms: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let secs = epoch_ms.div_euclid(MILLIS_PER_SECOND);
    let days = secs.div_euclid(SECS_PER_DAY as i64);
    let secs_of_day = secs.rem_euclid(SECS_PER_DAY as i64);
    let hours = secs_of_day / SECS_PER_HOUR as i64;
    let minutes = (secs_of_day % SECS_PER_HOUR as i64) / SECS_PER_MINUTE as i64;
    let seconds = secs_of_day % SECS_PER_MINUTE as i64;
    // 1970-01-01 was a Thursday (weekday index 4 with Sunday = 0).
    let weekday = WEEKDAYS[((days + UNIX_EPOCH_WEEKDAY).rem_euclid(7)) as usize];
    let (year, month, day) = civil_from_days(days);
    format!(
        "{weekday}, {day:02} {} {year:04} {hours:02}:{minutes:02}:{seconds:02} GMT",
        MONTHS[(month - 1) as usize]
    )
}

/// In-process per-upload PATCH lock (single node, FR-O4). The guard
/// removes the id from the set on drop; a waiter polls every
/// [`TUS_LOCK_POLL_MS`].
static UPLOAD_LOCKS: OnceLock<tokio::sync::Mutex<HashSet<String>>> = OnceLock::new();

fn locks() -> &'static tokio::sync::Mutex<HashSet<String>> {
    UPLOAD_LOCKS.get_or_init(|| tokio::sync::Mutex::new(HashSet::new()))
}

/// Guard holding one upload id's PATCH lock.
pub struct UploadLockGuard {
    id: String,
}

impl Drop for UploadLockGuard {
    fn drop(&mut self) {
        if let Some(mutex) = UPLOAD_LOCKS.get() {
            // Non-blocking removal: the set is only ever touched here
            // and in lock_upload, so a held lock is released promptly.
            if let Ok(mut set) = mutex.try_lock() {
                set.remove(&self.id);
            }
        }
    }
}

/// Acquire the PATCH lock for `upload_id`, waiting if another request
/// holds it.
pub async fn lock_upload(upload_id: &str) -> UploadLockGuard {
    loop {
        {
            let mut set = locks().lock().await;
            if set.insert(upload_id.to_string()) {
                return UploadLockGuard {
                    id: upload_id.to_string(),
                };
            }
        }
        tokio::time::sleep(Duration::from_millis(TUS_LOCK_POLL_MS)).await;
    }
}

/// Parse an `Upload-Checksum` header value (`<algorithm> <base64>`).
/// Returns `None` when the header is absent.
pub fn parse_upload_checksum(header: Option<&str>) -> AppResult<Option<ChunkChecksum>> {
    let Some(header) = header else {
        return Ok(None);
    };
    let (algorithm, digest) = header
        .split_once(' ')
        .ok_or_else(|| AppError::validation_failed("tus.invalid_checksum"))?;
    if algorithm.is_empty() || digest.is_empty() {
        return Err(AppError::validation_failed("tus.invalid_checksum"));
    }
    Ok(Some((algorithm.to_string(), digest.to_string())))
}

/// Parse a `Tus-Resumable` header: it must be exactly `1.0.0`.
/// Anything else (including absent) is a protocol violation; the route
/// layer answers 412 with `Tus-Version`.
pub fn require_tus_resumable(header: Option<&str>) -> AppResult<()> {
    match header {
        Some(value) if value.trim() == TUS_VERSION => Ok(()),
        _ => Err(AppError::validation_failed("tus.unsupported_version")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::SqlitePool;

    const TEST_USER_ID: &str = "user-test-1";

    async fn test_db() -> Db {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrations must apply");
        Db::from_pool(pool)
    }

    async fn seed_user(db: &Db) {
        let now_ms = now_epoch_ms();
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, created_at, updated_at) \
             VALUES (?, ?, 'x', 'Test', ?, ?)",
        )
        .bind(TEST_USER_ID)
        .bind("test@example.invalid")
        .bind(now_ms)
        .bind(now_ms)
        .execute(db.pool())
        .await
        .expect("seed user");
    }

    fn test_config(staging_dir: &Path) -> Config {
        let mut vars = std::collections::HashMap::new();
        vars.insert(
            "OPEN_DRIVE_STAGING_DIR".to_string(),
            staging_dir.to_string_lossy().to_string(),
        );
        vars.insert(
            "OPEN_DRIVE_SECRET_KEY".to_string(),
            "test-only-secret-key".to_string(),
        );
        Config::from_map(&vars).expect("test config")
    }

    fn actor() -> Actor {
        Actor::new(TEST_USER_ID, false)
    }

    fn meta() -> RequestMeta {
        RequestMeta::default()
    }

    fn filename_metadata(name: &str) -> TusMetadata {
        let encoded = base64::engine::general_purpose::STANDARD.encode(name);
        TusMetadata::parse(Some(&format!("filename {encoded}"))).expect("metadata")
    }

    #[test]
    fn http_dates_match_the_known_vectors() {
        // Verified against `date -d @0 -u` and `date -d @1765200000 -u`.
        assert_eq!(format_http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(
            format_http_date(1_765_200_000_000),
            "Mon, 08 Dec 2025 13:20:00 GMT"
        );
    }

    #[test]
    fn metadata_parses_filename_and_rejects_duplicates_and_bad_base64() {
        let parsed = TusMetadata::parse(Some("filename aGVsbG8udHh0")).expect("parse");
        assert_eq!(parsed.filename().as_deref(), Some("hello.txt"));
        assert_eq!(parsed.to_header(), "filename aGVsbG8udHh0");
        assert!(TusMetadata::parse(Some("filename YQ==,filename Yg==")).is_err());
        assert!(TusMetadata::parse(Some("filename !!!")).is_err());
        assert!(TusMetadata::parse(Some("bad key YQ==")).is_err());
        assert!(TusMetadata::parse(None).expect("none").filename().is_none());
        let empty = TusMetadata::parse(Some("filename")).expect("key only");
        assert_eq!(empty.get_bytes("filename"), Some(Vec::new()));
    }

    #[test]
    fn metadata_sha256_must_be_well_formed_hex() {
        let good = format!("sha256 {}", "a".repeat(SHA256_HEX_LEN));
        let parsed = TusMetadata::parse(Some(&good)).expect("parse");
        assert_eq!(parsed.sha256_hex(), Some("a".repeat(SHA256_HEX_LEN)));
        let bad = TusMetadata::parse(Some("sha256 zz")).expect("parse");
        assert!(bad.sha256_hex().is_none());
    }

    #[test]
    fn tus_resumable_must_be_exactly_1_0_0() {
        assert!(require_tus_resumable(Some("1.0.0")).is_ok());
        assert!(require_tus_resumable(None).is_err());
        assert!(require_tus_resumable(Some("0.2.2")).is_err());
    }

    #[tokio::test]
    async fn offset_bookkeeping_rejects_stale_offsets_and_completes() {
        let db = test_db().await;
        seed_user(&db).await;
        let dir = std::env::temp_dir().join(format!("od-tus-test-{}", Id::new()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config = test_config(&dir);
        let blobs = crate::storage::LocalBlobStore::new(dir.join("blobs"));
        let jobs = JobQueue::new(db.clone());
        let (session, is_new) = create_upload(
            &db,
            &config,
            &actor(),
            None,
            10,
            filename_metadata("hello.txt"),
            None,
        )
        .await
        .expect("create");
        assert!(is_new);
        // Stale offset: server is at 0, client claims 5.
        let stale = append_chunk(
            &db,
            &blobs,
            &jobs,
            AppendChunkParams {
                actor: &actor(),
                meta: &meta(),
                upload_id: &session.id,
                expected_offset: 5,
                checksum: None,
                default_quota_bytes: crate::config::DEFAULT_QUOTA_BYTES,
            },
            &b"hello"[..],
        )
        .await;
        assert!(matches!(stale, Err(AppError::OffsetMismatch)));
        // First chunk: 5 bytes.
        let first = append_chunk(
            &db,
            &blobs,
            &jobs,
            AppendChunkParams {
                actor: &actor(),
                meta: &meta(),
                upload_id: &session.id,
                expected_offset: 0,
                checksum: None,
                default_quota_bytes: crate::config::DEFAULT_QUOTA_BYTES,
            },
            &b"hello"[..],
        )
        .await
        .expect("first chunk");
        assert_eq!(first.new_offset, 5);
        assert!(first.completed.is_none());
        // Resume after the (simulated) kill: HEAD-equivalent offset is 5.
        let resumed = get_upload(&db, &actor(), &session.id).await.expect("get");
        assert_eq!(resumed.upload_offset, 5);
        // Wrong checksum on the final chunk: nothing is kept.
        let bad_digest = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
        let bad = append_chunk(
            &db,
            &blobs,
            &jobs,
            AppendChunkParams {
                actor: &actor(),
                meta: &meta(),
                upload_id: &session.id,
                expected_offset: 5,
                checksum: Some(("sha256".to_string(), bad_digest)),
                default_quota_bytes: crate::config::DEFAULT_QUOTA_BYTES,
            },
            &b"world"[..],
        )
        .await;
        assert!(bad.is_err());
        assert_eq!(bad.unwrap_err().message_key(), "tus.checksum_mismatch");
        let after_bad = get_upload(&db, &actor(), &session.id).await.expect("get");
        assert_eq!(after_bad.upload_offset, 5);
        // Correct final chunk completes the upload and promotes the file.
        let done = append_chunk(
            &db,
            &blobs,
            &jobs,
            AppendChunkParams {
                actor: &actor(),
                meta: &meta(),
                upload_id: &session.id,
                expected_offset: 5,
                checksum: None,
                default_quota_bytes: crate::config::DEFAULT_QUOTA_BYTES,
            },
            &b"world"[..],
        )
        .await
        .expect("final chunk");
        assert_eq!(done.new_offset, 10);
        let completed = done.completed.expect("must complete");
        assert_eq!(completed.size_bytes, 10);
        let file = crate::services::files::get_file(&db, &actor(), &completed.file_id)
            .await
            .expect("promoted file must exist");
        assert_eq!(file.name, "hello.txt");
        // A retried final PATCH replays the original outcome (item
        // 4a): same file, no second version, no second
        // `file.uploaded` event.
        let replay = append_chunk(
            &db,
            &blobs,
            &jobs,
            AppendChunkParams {
                actor: &actor(),
                meta: &meta(),
                upload_id: &session.id,
                expected_offset: 10,
                checksum: None,
                default_quota_bytes: crate::config::DEFAULT_QUOTA_BYTES,
            },
            &b""[..],
        )
        .await
        .expect("retried final chunk replays");
        assert_eq!(replay.new_offset, 10);
        let replayed = replay.completed.expect("replay must complete");
        assert_eq!(replayed.file_id, completed.file_id);
        let versions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM versions WHERE file_id = ?")
            .bind(&completed.file_id)
            .fetch_one(db.pool())
            .await
            .expect("count versions");
        assert_eq!(versions, 1);
        let events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_events WHERE file_id = ? AND event_type = 'file.uploaded'",
        )
        .bind(&completed.file_id)
        .fetch_one(db.pool())
        .await
        .expect("count events");
        assert_eq!(events, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn terminate_expired_upload_cleans_up_instead_of_failing() {
        // Phase 2, item 2.1: cancelling an upload whose session already
        // expired must remove the staging file and row (204), not
        // surface the expiry as an error; a second terminate is
        // NotFound (the session is gone).
        let db = test_db().await;
        seed_user(&db).await;
        let dir = std::env::temp_dir().join(format!("od-tus-test-{}", Id::new()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config = test_config(&dir);
        let (session, _) = create_upload(
            &db,
            &config,
            &actor(),
            None,
            4,
            filename_metadata("gone.txt"),
            None,
        )
        .await
        .expect("create");
        let staging = PathBuf::from(&session.staging_path);
        assert!(staging.exists());
        sqlx::query("UPDATE uploads SET expires_at = 0 WHERE id = ?")
            .bind(&session.id)
            .execute(db.pool())
            .await
            .expect("expire");
        // The session reads as expired…
        let expired = get_upload(&db, &actor(), &session.id).await;
        assert!(matches!(expired, Err(AppError::ValidationFailed { .. })));
        // …but terminating it succeeds and cleans up.
        terminate_upload(&db, &actor(), &session.id)
            .await
            .expect("terminate expired");
        assert!(!staging.exists());
        let row: Option<UploadSession> = sqlx::query_as("SELECT * FROM uploads WHERE id = ?")
            .bind(&session.id)
            .fetch_optional(db.pool())
            .await
            .expect("row lookup");
        assert!(row.is_none());
        let again = terminate_upload(&db, &actor(), &session.id).await;
        assert!(matches!(again, Err(AppError::NotFound)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn idempotency_key_replays_creation_and_expiry_sweeps() {
        let db = test_db().await;
        seed_user(&db).await;
        let dir = std::env::temp_dir().join(format!("od-tus-test-{}", Id::new()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config = test_config(&dir);
        let key = Some("idem-1".to_string());
        let (first, is_new) = create_upload(
            &db,
            &config,
            &actor(),
            None,
            4,
            filename_metadata("a.txt"),
            key.clone(),
        )
        .await
        .expect("create");
        assert!(is_new);
        let (second, is_new) = create_upload(
            &db,
            &config,
            &actor(),
            None,
            4,
            filename_metadata("a.txt"),
            key,
        )
        .await
        .expect("replay");
        assert!(!is_new);
        assert_eq!(first.id, second.id);
        // Oversize creation is a 413.
        let big = create_upload(
            &db,
            &config,
            &actor(),
            None,
            config.tus_max_upload_bytes + 1,
            filename_metadata("big.bin"),
            None,
        )
        .await;
        assert!(matches!(big, Err(AppError::PayloadTooLarge)));
        // Expire the session and sweep it.
        sqlx::query("UPDATE uploads SET expires_at = 0 WHERE id = ?")
            .bind(&first.id)
            .execute(db.pool())
            .await
            .expect("expire");
        let swept = expire_uploads(&db, now_epoch_ms()).await.expect("sweep");
        assert_eq!(swept, 1);
        assert!(get_upload(&db, &actor(), &first.id).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
