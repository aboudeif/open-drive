//! Background-job handlers for compression and thumbnails (doc 02
//! FR-C8, FR-D4; doc 03 §2.6, §6 steps 3.6/3.10).
//!
//! The durable queue itself lives in `jobs.rs`; this module owns the
//! *handlers* for kinds `compress` and `thumbnails`, exposed two ways:
//!
//! - [`dispatch`] — the free function the worker calls with a kind
//!   string and a JSON payload. Kind `extract_text` is Stream 6's job:
//!   it is dispatched here to [`handle_extract_text`] (Stream 6), so a
//!   text job runs the real extraction instead of failing closed.
//! - [`CompressionJobHandler`] / [`ThumbnailJobHandler`] — the
//!   [`JobHandler`] trait adapters the worker loop registers (see the
//!   wiring snippet `snippets/compression-jobs-patch.md`).
//!
//! Both jobs run after upload completes, never on the request path
//! (FR-C8, NFR-P3). CPU-heavy encodes run inside
//! [`jobs::run_blocking`] (never blocking the async runtime), behind a
//! semaphore capped at [`crate::config::JOB_CONCURRENCY_COMPRESS`] and a timeout of
//! [`JOB_TIMEOUT_SECS_DEFAULT`]. The UI shows the original size
//! immediately; the compressed size + saving appear when the job
//! finishes and writes its [`CompressionReport`].
//!
//! Idempotency: a `compress` job for a version that already has a
//! report is a no-op (FR-C10: never re-encode more than once). A job
//! whose file/version rows are gone (deleted while queued) completes
//! quietly instead of retrying forever.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::audit::{ActivityEvent, ActorKind};
use crate::config::{COMPRESSION_MAX_INPUT_BYTES, Config, JOB_TIMEOUT_SECS_DEFAULT};
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::hash::hash_bytes;
use crate::jobs::{Job, JobHandler, JobKind, run_blocking};
use crate::services::compression::{
    CompressedOutcome, CompressionMode, build_report, compress_bytes, find_report_for_version,
    resolve_preset, store_report_tx,
};
use crate::services::extraction::{ExtractCtx, ExtractPayload, handle_extract_text};
use crate::services::media::{
    Detection, FileCategory, ThumbnailStore, detect, extract_metadata, file_extension,
    generate_thumbnails, to_classification,
};
use crate::storage::{BlobStore, LocalBlobStore};

use super::Actor;

/// Everything a compression/media job handler needs: the database, the
/// blob store, the resolved config, and the encode semaphore. Built
/// once at startup; cheap to clone into each handler.
#[derive(Debug, Clone)]
pub struct JobCtx {
    pub db: Db,
    pub blobs: LocalBlobStore,
    pub config: Arc<Config>,
    /// Permits for concurrent image encodes (FR-C8 cap).
    pub compress_permits: Arc<Semaphore>,
}

impl JobCtx {
    /// Build a context from the pieces `AppState` already owns.
    pub fn new(config: Arc<Config>, db: Db, blobs: LocalBlobStore) -> Self {
        let permits = config.job_concurrency_compress.max(1);
        Self {
            db,
            blobs,
            config,
            compress_permits: Arc::new(Semaphore::new(permits)),
        }
    }

    /// The thumbnail store for this instance (thumbnails live beside,
    /// not inside, the content-addressed blob tree).
    pub fn thumbnail_store(&self) -> ThumbnailStore {
        ThumbnailStore::from_blob_root(self.blobs.root())
    }
}

/// Payload of a `compress` / `thumbnails` job, enqueued by Stream 3's
/// upload completion (doc 03 §6 step 3.6). The blob hash must match the
/// version row, or the payload is stale and the job fails validation.
#[derive(Debug, Clone, Deserialize)]
struct FileJobPayload {
    file_id: String,
    version_id: String,
    blob_hash: String,
}

/// One version row, as the compress job needs it.
#[derive(Debug, sqlx::FromRow)]
struct VersionRow {
    file_id: String,
    blob_hash: String,
    size_bytes: i64,
}

/// One file row, as the compress/thumbnail jobs need it.
#[derive(Debug, sqlx::FromRow)]
struct FileRow {
    id: String,
    owner_id: String,
    name: String,
    detected_mime: Option<String>,
}

/// One user row, as the compress job needs it (preset + settings JSON).
#[derive(Debug, sqlx::FromRow)]
struct UserRow {
    compression_preset: String,
    settings: String,
}

/// Dispatch one job by kind string. Returns `Ok` when the work is done
/// (or is a permanent no-op, e.g. the file was deleted while queued);
/// returns `Err` only for retryable failures.
pub async fn dispatch(kind: &str, payload: Value, ctx: &JobCtx) -> AppResult<()> {
    match kind {
        "compress" => handle_compress(payload, ctx).await,
        "thumbnails" => handle_thumbnails(payload, ctx).await,
        "extract_text" => {
            let payload: ExtractPayload = serde_json::from_value(payload)?;
            let extract_ctx = ExtractCtx {
                db: ctx.db.clone(),
                blobs: Arc::new(ctx.blobs.clone()),
            };
            handle_extract_text(&extract_ctx, &payload).await
        }
        _ => Err(AppError::validation_failed("job.unknown_kind")),
    }
}

/// The `compress` job (FR-C1–C15).
async fn handle_compress(payload: Value, ctx: &JobCtx) -> AppResult<()> {
    let payload: FileJobPayload = serde_json::from_value(payload)?;
    let Some(version) = fetch_version(ctx, &payload.version_id).await? else {
        tracing::warn!(version_id = %payload.version_id, "compress job: version gone, skipping");
        return Ok(());
    };
    if version.file_id != payload.file_id || version.blob_hash != payload.blob_hash {
        return Err(AppError::validation_failed("job.stale_payload"));
    }
    let Some(file) = fetch_file(ctx, &payload.file_id).await? else {
        tracing::warn!(file_id = %payload.file_id, "compress job: file gone, skipping");
        return Ok(());
    };
    // Never re-encode a version that already has a report (FR-C10).
    if find_report_for_version(ctx.db.pool(), &file.id, &payload.version_id)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let user = fetch_user(ctx, &file.owner_id).await?;
    let settings = resolve_preset(&user.compression_preset, Some(&user.settings))?;
    let original_size = u64::try_from(version.size_bytes).unwrap_or(0);

    // Inputs above the cap are never loaded into memory: report them
    // as Off with a note key instead of failing the job (FR-C8 cap).
    if original_size > COMPRESSION_MAX_INPUT_BYTES {
        let report = build_report(
            &file.id,
            &payload.version_id,
            &settings,
            original_size,
            &CompressedOutcome {
                output: None,
                mode: CompressionMode::Off,
                quality: None,
                png_level: None,
                metadata_stripped: false,
                icc_preserved: false,
                note_key: Some("compression.note.input_too_large"),
            },
            None,
        );
        let mut tx = ctx.db.pool().begin().await?;
        store_report_tx(&mut tx, &file.owner_id, &report).await?;
        tx.commit().await?;
        return Ok(());
    }

    let bytes = read_blob_bytes(ctx, &payload.blob_hash, original_size).await?;
    // The thumbnails job normally classifies first, but job order is
    // not guaranteed: classify inline when the row has no detected MIME
    // yet, so compression never runs on an unknown type (FR-C15
    // fail-closed, FR-D2).
    let detected_mime = match file.detected_mime.clone() {
        Some(mime) => Some(mime),
        None => {
            let (detection, _metadata) = classify_and_store(ctx, &file, &bytes).await?;
            detection.detected_mime
        }
    };
    let extension = file_extension(&file.name);
    let permit = ctx
        .compress_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| {
            tracing::error!("compress semaphore closed");
            AppError::Internal
        })?;
    let timeout = Duration::from_secs(JOB_TIMEOUT_SECS_DEFAULT);
    // The blocking closure below moves `settings`; the report built
    // after it needs the same settings, so clone for the closure.
    let settings_for_job = settings.clone();
    let outcome = tokio::time::timeout(
        timeout,
        run_blocking(move || {
            let outcome = compress_bytes(
                &bytes,
                detected_mime.as_deref(),
                extension.as_deref(),
                &settings_for_job,
            )?;
            Ok(outcome)
        }),
    )
    .await
    .map_err(|_| {
        tracing::error!(file_id = %file.id, "compress job timed out");
        AppError::Internal
    })??;
    drop(permit);

    // Store the compressed copy as a derived blob (content-addressed,
    // deduplicated like any blob) only when one was produced. The
    // original version row is untouched (FR-C10, FR-F7): in the MVP the
    // original blob is always kept, because the version row references
    // it and downloads return it by default. `keep_original: false`
    // therefore does not delete anything yet; it is recorded in the
    // settings for the later replacement flow.
    let compressed_blob_hash = match &outcome.output {
        Some(output) => {
            let hash = hash_bytes(output);
            // `put` takes an owned `'static` reader, so the bytes are
            // cloned into a `Cursor` instead of borrowed from `outcome`.
            ctx.blobs
                .put(&hash, Box::pin(std::io::Cursor::new(output.clone())))
                .await?;
            Some(hash)
        }
        None => None,
    };
    let report = build_report(
        &file.id,
        &payload.version_id,
        &settings,
        original_size,
        &outcome,
        // Cloned: the hash is still needed below for the derived-blob
        // row insert (the report's FK target) before the report itself
        // is stored.
        compressed_blob_hash.clone(),
    );
    let mut tx = ctx.db.pool().begin().await?;
    // The report's `compressed_blob_hash` is a foreign key to `blobs`
    // (migration 0017) and foreign keys are enforced (`Db::connect`
    // sets `foreign_keys = ON`): the derived blob needs its row
    // before the report can reference it, or the insert fails with a
    // foreign-key violation. The blob *file* above is not enough —
    // only the row makes the hash a valid FK target. Same upsert
    // shape as the upload path (`finalize_transaction`):
    // per-user content-addressed dedup, one reference per report —
    // the derived blob belongs to the file's owner, never to another
    // user who compressed identical bytes.
    if let (Some(hash), Some(output)) = (&compressed_blob_hash, &outcome.output) {
        sqlx::query(
            "INSERT INTO blobs (owner_id, hash, size_bytes, ref_count, sha256, created_at) \
             VALUES (?, ?, ?, 1, NULL, ?) \
             ON CONFLICT(owner_id, hash) DO UPDATE SET ref_count = ref_count + 1",
        )
        .bind(&file.owner_id)
        .bind(hash)
        .bind(i64::try_from(output.len()).unwrap_or(i64::MAX))
        .bind(now_epoch_ms())
        .execute(&mut *tx)
        .await?;
    }
    store_report_tx(&mut tx, &file.owner_id, &report).await?;
    // The audit event commits in the same transaction as the report
    // (FR-L2, NFR-R1). Only real compression work is logged; Off /
    // already-optimized outcomes are visible in the report itself.
    if !matches!(report.mode, CompressionMode::Off) {
        let mut event =
            ActivityEvent::file_action(&file.owner_id, "file.compressed", &file.id, &file.name);
        event.actor_kind = ActorKind::System;
        event.actor_id = None;
        event.version_id = Some(payload.version_id.clone());
        event.details = json!({
            "preset": report.preset,
            "mode": report.mode.as_str(),
            "original_size_bytes": report.original_size_bytes,
            "compressed_size_bytes": report.compressed_size_bytes,
        });
        crate::audit::record(&mut tx, &event).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The `thumbnails` job (FR-D4): generate the 256 px + 1280 px
/// thumbnails for one version and store them as derived files.
async fn handle_thumbnails(payload: Value, ctx: &JobCtx) -> AppResult<()> {
    let payload: FileJobPayload = serde_json::from_value(payload)?;
    let Some(version) = fetch_version(ctx, &payload.version_id).await? else {
        tracing::warn!(version_id = %payload.version_id, "thumbnails job: version gone, skipping");
        return Ok(());
    };
    if version.file_id != payload.file_id || version.blob_hash != payload.blob_hash {
        return Err(AppError::validation_failed("job.stale_payload"));
    }
    let Some(file) = fetch_file(ctx, &payload.file_id).await? else {
        tracing::warn!(file_id = %payload.file_id, "thumbnails job: file gone, skipping");
        return Ok(());
    };
    let original_size = u64::try_from(version.size_bytes).unwrap_or(0);
    if original_size > COMPRESSION_MAX_INPUT_BYTES {
        tracing::warn!(file_id = %file.id, "thumbnails job: input too large, skipping");
        return Ok(());
    }
    // Already have both sizes? Regenerating is harmless but wasteful;
    // the upload path enqueues this job once per version.
    let store = ctx.thumbnail_store();
    let grid_exists = store
        .exists(&file.id, crate::config::THUMBNAIL_GRID_PX)
        .await?;
    let lightbox_exists = store
        .exists(&file.id, crate::config::THUMBNAIL_LIGHTBOX_PX)
        .await?;
    if grid_exists && lightbox_exists {
        return Ok(());
    }
    let bytes = read_blob_bytes(ctx, &payload.blob_hash, original_size).await?;

    // Classification + metadata are stored once at upload (FR-D2,
    // FR-D6). If the upload path deferred them, this job backfills them
    // from the same bytes before generating thumbnails.
    let (detection, metadata) = classify_and_store(ctx, &file, &bytes).await?;

    match detection.category {
        FileCategory::Image => {
            let timeout = Duration::from_secs(JOB_TIMEOUT_SECS_DEFAULT);
            // A generation failure here is permanent, not retryable: the bytes
            // reached the decoder only when classification called them an
            // image, so a decode failure (or a decompression-bomb rejection)
            // means the file has no usable thumbnails — retrying three times
            // cannot change that. Log it and succeed without thumbnails; only
            // a timeout stays `Internal` (transient, worth retrying).
            let thumbnails = match tokio::time::timeout(
                timeout,
                run_blocking(move || generate_thumbnails(&bytes)),
            )
            .await
            {
                Ok(Ok(thumbnails)) => thumbnails,
                Ok(Err(err)) => {
                    tracing::warn!(file_id = %file.id, error = %err, "thumbnails job: image undecodable, skipping thumbnails");
                    return Ok(());
                }
                Err(_) => {
                    tracing::error!(file_id = %file.id, "thumbnails job timed out");
                    return Err(AppError::Internal);
                }
            };
            for (size_px, png_bytes) in thumbnails {
                store.put(&file.id, size_px, &png_bytes).await?;
            }
            Ok(())
        }
        FileCategory::Audio => {
            // Item 2.4: embedded cover art is served through the
            // existing thumbnail path (no second mechanism) — decode
            // it with the same decompression-bomb caps as image
            // thumbnails and store both sizes. No artwork (or
            // undecodable artwork) means no thumbnail, as before.
            let Some(artwork) = metadata.artwork else {
                return Ok(());
            };
            let timeout = Duration::from_secs(JOB_TIMEOUT_SECS_DEFAULT);
            let thumbnails = match tokio::time::timeout(
                timeout,
                run_blocking(move || generate_thumbnails(&artwork)),
            )
            .await
            {
                Ok(Ok(thumbnails)) => thumbnails,
                Ok(Err(err)) => {
                    tracing::warn!(file_id = %file.id, error = %err, "thumbnails job: audio artwork undecodable, skipping thumbnails");
                    return Ok(());
                }
                Err(_) => {
                    tracing::error!(file_id = %file.id, "thumbnails job timed out");
                    return Err(AppError::Internal);
                }
            };
            for (size_px, png_bytes) in thumbnails {
                store.put(&file.id, size_px, &png_bytes).await?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Detect + extract metadata for one file's bytes and store the result
/// through Stream 3's `apply_classification` — the single writer of the
/// `files` classification columns (cross-stream contract). Returns the
/// detection and the extracted metadata, so the caller can use the
/// fresh MIME instead of the possibly-stale row value (and, for audio,
/// the embedded artwork without re-reading the bytes).
async fn classify_and_store(
    ctx: &JobCtx,
    file: &FileRow,
    bytes: &[u8],
) -> AppResult<(Detection, crate::services::media::FileMetadata)> {
    let detection = detect(bytes, &file.name);
    let metadata = extract_metadata(bytes, &detection);
    let classification = to_classification(&detection, &metadata);
    let actor = Actor::new(&file.owner_id, false);
    super::files::apply_classification(&ctx.db, &actor, &file.id, &classification).await?;
    Ok((detection, metadata))
}

/// Read a blob's bytes into memory, refusing to exceed the configured
/// input cap (the caller checked the version size first; this is the
/// second, streaming check, so a lying size cannot exhaust memory).
async fn read_blob_bytes(ctx: &JobCtx, blob_hash: &str, expected_size: u64) -> AppResult<Vec<u8>> {
    use futures::StreamExt;
    if expected_size > COMPRESSION_MAX_INPUT_BYTES {
        return Err(AppError::PayloadTooLarge);
    }
    let mut stream = ctx.blobs.get(blob_hash).await?.ok_or(AppError::NotFound)?;
    let mut bytes = Vec::with_capacity(usize::try_from(expected_size).unwrap_or(0));
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if bytes.len() as u64 + chunk.len() as u64 > COMPRESSION_MAX_INPUT_BYTES {
            return Err(AppError::PayloadTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn fetch_version(ctx: &JobCtx, version_id: &str) -> AppResult<Option<VersionRow>> {
    Ok(
        sqlx::query_as("SELECT file_id, blob_hash, size_bytes FROM versions WHERE id = ?")
            .bind(version_id)
            .fetch_optional(ctx.db.pool())
            .await?,
    )
}

async fn fetch_file(ctx: &JobCtx, file_id: &str) -> AppResult<Option<FileRow>> {
    Ok(
        sqlx::query_as("SELECT id, owner_id, name, detected_mime FROM files WHERE id = ?")
            .bind(file_id)
            .fetch_optional(ctx.db.pool())
            .await?,
    )
}

async fn fetch_user(ctx: &JobCtx, user_id: &str) -> AppResult<UserRow> {
    sqlx::query_as("SELECT compression_preset, settings FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(ctx.db.pool())
        .await?
        .ok_or(AppError::NotFound)
}

/// [`JobHandler`] adapter for kind `compress`.
pub struct CompressionJobHandler {
    ctx: JobCtx,
}

impl CompressionJobHandler {
    /// Build a handler sharing the given context.
    pub fn new(ctx: JobCtx) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl JobHandler for CompressionJobHandler {
    fn kind(&self) -> JobKind {
        JobKind::Compress
    }

    async fn handle(&self, job: &Job) -> AppResult<()> {
        dispatch(job.kind.as_str(), job.payload.clone(), &self.ctx).await
    }
}

/// [`JobHandler`] adapter for kind `thumbnails`.
pub struct ThumbnailJobHandler {
    ctx: JobCtx,
}

impl ThumbnailJobHandler {
    /// Build a handler sharing the given context.
    pub fn new(ctx: JobCtx) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl JobHandler for ThumbnailJobHandler {
    fn kind(&self) -> JobKind {
        JobKind::Thumbnails
    }

    async fn handle(&self, job: &Job) -> AppResult<()> {
        dispatch(job.kind.as_str(), job.payload.clone(), &self.ctx).await
    }
}

/// [`JobHandler`] adapter for kind `extract_text` (FR-Q2).
pub struct ExtractTextJobHandler {
    ctx: JobCtx,
}

impl ExtractTextJobHandler {
    /// Build a handler sharing the given context.
    pub fn new(ctx: JobCtx) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl JobHandler for ExtractTextJobHandler {
    fn kind(&self) -> JobKind {
        JobKind::ExtractText
    }

    async fn handle(&self, job: &Job) -> AppResult<()> {
        dispatch(job.kind.as_str(), job.payload.clone(), &self.ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-only file id.
    const TEST_FILE_ID: &str = "file-1";
    /// Test-only version id.
    const TEST_VERSION_ID: &str = "version-1";

    #[tokio::test]
    async fn dispatch_rejects_unknown_kind() {
        // The kind routing is what this test pins.
        // (The `extract_text` path is covered by Stream 6's own tests
        // in `services/extraction.rs`, not by this routing test.)
        let config =
            Arc::new(Config::from_map(&std::collections::HashMap::new()).expect("test config"));
        let pool = sqlx::SqlitePool::connect_lazy("sqlite::memory:").expect("test pool");
        let ctx = JobCtx::new(
            config,
            Db::from_pool(pool),
            LocalBlobStore::new(std::path::PathBuf::from("/tmp/open-drive-test-blobs")),
        );
        let err = dispatch("teleport", json!({}), &ctx)
            .await
            .expect_err("unknown kind must fail");
        assert_eq!(err.message_key(), "job.unknown_kind");
        let _ = (TEST_FILE_ID, TEST_VERSION_ID);
    }

    #[tokio::test]
    async fn handler_kinds_match_the_queue_contract() {
        let config =
            Arc::new(Config::from_map(&std::collections::HashMap::new()).expect("test config"));
        let pool = sqlx::SqlitePool::connect_lazy("sqlite::memory:").expect("test pool");
        let ctx = JobCtx::new(
            config,
            Db::from_pool(pool),
            LocalBlobStore::new(std::path::PathBuf::from("/tmp/open-drive-test-blobs")),
        );
        assert_eq!(
            CompressionJobHandler::new(ctx.clone()).kind(),
            JobKind::Compress
        );
        assert_eq!(ThumbnailJobHandler::new(ctx).kind(), JobKind::Thumbnails);
    }
}
