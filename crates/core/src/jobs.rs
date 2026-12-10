//! Durable background-job queue (doc 03 §3, job queue component).
//!
//! Jobs are rows in the `jobs` table, so work survives restarts: a job is
//! enqueued (status `pending`), claimed by the worker (status `running`),
//! then completed or failed with an attempts counter. CPU-heavy work
//! (encodes, extraction) runs via [`run_blocking`] so it never blocks the
//! async runtime (FR-C8). The worker is single-instance in the MVP
//! (single node, FR-O4); the claim is an atomic conditional update so a
//! second worker could never take the same job twice.
//!
//! Job kinds (doc 03 §4.1): `compress`, `extract_text`, `thumbnails`,
//! `prune_versions`, `gc_blobs`, `archive_log`, `prune_thumbnails`
//! (Phase 2 item 2.6: the hourly orphan-thumbnail sweep). The
//! *handlers* for each kind are Stream 6's services; this module only
//! owns the queue mechanics and the [`JobHandler`] trait they implement.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{JOB_MAX_ATTEMPTS, JOB_POLL_INTERVAL_SECS};
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::types::Id;

/// The kinds of background job. The stored string is the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Compress,
    ExtractText,
    Thumbnails,
    PruneVersions,
    GcBlobs,
    ArchiveLog,
    PruneThumbnails,
}

impl JobKind {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Compress => "compress",
            Self::ExtractText => "extract_text",
            Self::Thumbnails => "thumbnails",
            Self::PruneVersions => "prune_versions",
            Self::GcBlobs => "gc_blobs",
            Self::ArchiveLog => "archive_log",
            Self::PruneThumbnails => "prune_thumbnails",
        }
    }

    /// Parse a stored string. Unknown kinds are a data defect.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "compress" => Ok(Self::Compress),
            "extract_text" => Ok(Self::ExtractText),
            "thumbnails" => Ok(Self::Thumbnails),
            "prune_versions" => Ok(Self::PruneVersions),
            "gc_blobs" => Ok(Self::GcBlobs),
            "archive_log" => Ok(Self::ArchiveLog),
            "prune_thumbnails" => Ok(Self::PruneThumbnails),
            _ => Err(AppError::validation_failed("job.unknown_kind")),
        }
    }

    /// All kinds, for tests and admin tooling.
    pub fn all() -> [JobKind; 7] {
        [
            Self::Compress,
            Self::ExtractText,
            Self::Thumbnails,
            Self::PruneVersions,
            Self::GcBlobs,
            Self::ArchiveLog,
            Self::PruneThumbnails,
        ]
    }
}

/// Lifecycle of a job row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Running,
    Completed,
    Failed,
}

impl JobStatus {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    /// Parse a stored string.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            _ => Err(AppError::validation_failed("job.unknown_status")),
        }
    }
}

/// One job row, as read back from the database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub kind: JobKind,
    pub payload: Value,
    pub status: JobStatus,
    pub attempts: u32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// A handler for one job kind, implemented by the owning service
/// (Stream 6). Handlers receive the full [`Job`] and do the work.
#[async_trait]
pub trait JobHandler: Send + Sync {
    /// The kind this handler serves.
    fn kind(&self) -> JobKind;

    /// Do the work. Returning `Err` marks the attempt failed (and the
    /// job retried until [`JOB_MAX_ATTEMPTS`], then failed).
    async fn handle(&self, job: &Job) -> AppResult<()>;
}

/// Run CPU-heavy work on the blocking thread pool (FR-C8). The closure
/// must be self-contained; anything it needs goes in by value.
pub async fn run_blocking<F, T>(work: F) -> AppResult<T>
where
    F: FnOnce() -> AppResult<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work).await?
}

/// The in-process job queue: enqueue + claim + complete/fail, plus the
/// worker loop that drives registered handlers.
#[derive(Debug, Clone)]
pub struct JobQueue {
    db: Db,
}

impl JobQueue {
    /// Create a queue backed by `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Enqueue a job (status `pending`) and return its id.
    pub async fn enqueue(&self, kind: JobKind, payload: Value) -> AppResult<String> {
        let id = Id::new().to_string();
        let now_ms = crate::db::now_epoch_ms();
        let payload_json = serde_json::to_string(&payload)?;
        sqlx::query(
            "INSERT INTO jobs (id, kind, payload, status, attempts, created_at, updated_at) \
             VALUES (?, ?, ?, 'pending', 0, ?, ?)",
        )
        .bind(&id)
        .bind(kind.as_str())
        .bind(payload_json)
        .bind(now_ms)
        .bind(now_ms)
        .execute(self.db.pool())
        .await?;
        Ok(id)
    }

    /// Atomically claim the oldest pending job: pick its id, then flip it
    /// to `running` only if it is still pending. Returns `None` when the
    /// queue is empty. The conditional update is what makes the claim
    /// safe if a second worker ever appears.
    pub async fn claim_next(&self) -> AppResult<Option<Job>> {
        let candidate: Option<String> = sqlx::query_scalar(
            "SELECT id FROM jobs WHERE status = 'pending' \
             ORDER BY created_at ASC, id ASC LIMIT 1",
        )
        .fetch_optional(self.db.pool())
        .await?;
        let Some(id) = candidate else {
            return Ok(None);
        };
        let claimed = sqlx::query(
            "UPDATE jobs SET status = 'running', attempts = attempts + 1, updated_at = ? \
             WHERE id = ? AND status = 'pending'",
        )
        .bind(crate::db::now_epoch_ms())
        .bind(&id)
        .execute(self.db.pool())
        .await?
        .rows_affected();
        if claimed == 0 {
            // Another worker took it between the SELECT and the UPDATE.
            return Ok(None);
        }
        self.find_by_id(&id).await
    }

    /// Mark a job completed.
    pub async fn complete(&self, job_id: &str) -> AppResult<()> {
        sqlx::query("UPDATE jobs SET status = 'completed', updated_at = ? WHERE id = ?")
            .bind(crate::db::now_epoch_ms())
            .bind(job_id)
            .execute(self.db.pool())
            .await?;
        Ok(())
    }

    /// Record a failed attempt. At [`JOB_MAX_ATTEMPTS`] the job is marked
    /// failed permanently; otherwise it returns to `pending` for retry.
    /// The error is logged server-side; the stored row keeps only the
    /// failure count, never the error text (which could leak details).
    pub async fn fail(&self, job: &Job, err: &AppError) -> AppResult<()> {
        tracing::error!(job_id = %job.id, kind = %job.kind.as_str(), error = %err, "job attempt failed");
        let next_status = if job.attempts >= JOB_MAX_ATTEMPTS {
            JobStatus::Failed
        } else {
            JobStatus::Pending
        };
        sqlx::query("UPDATE jobs SET status = ?, updated_at = ? WHERE id = ?")
            .bind(next_status.as_str())
            .bind(crate::db::now_epoch_ms())
            .bind(&job.id)
            .execute(self.db.pool())
            .await?;
        Ok(())
    }

    /// Fetch one job by id.
    pub async fn find_by_id(&self, job_id: &str) -> AppResult<Option<Job>> {
        let row: Option<JobRow> = sqlx::query_as("SELECT * FROM jobs WHERE id = ?")
            .bind(job_id)
            .fetch_optional(self.db.pool())
            .await?;
        row.map(JobRow::into_job).transpose()
    }

    /// Run the worker loop forever: claim jobs and dispatch them to the
    /// handler registered for their kind, polling every
    /// [`JOB_POLL_INTERVAL_SECS`] when the queue is empty. A job whose
    /// kind has no handler is failed immediately (a wiring defect, not
    /// a retryable error). The loop only ends when the process shuts
    /// down.
    ///
    /// Each tick DRAINS the queue instead of handling one job: with one
    /// job per tick, three jobs per upload (compress, extract_text,
    /// thumbnails) and a 5 s poll, an upload's extraction landed a
    /// minute or more after the upload under any backlog, so content
    /// search never caught up inside a 60 s window. Draining keeps the
    /// 5 s idle poll but processes a backlog back-to-back.
    pub async fn run_worker(&self, handlers: Vec<Arc<dyn JobHandler>>) {
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(JOB_POLL_INTERVAL_SECS));
        loop {
            interval.tick().await;
            loop {
                match self.claim_next().await {
                    Ok(Some(job)) => {
                        let handler = handlers.iter().find(|handler| handler.kind() == job.kind);
                        match handler {
                            Some(handler) => match handler.handle(&job).await {
                                Ok(()) => {
                                    if let Err(err) = self.complete(&job.id).await {
                                        tracing::error!(error = %err, "failed to mark job completed");
                                    }
                                }
                                Err(err) => {
                                    if let Err(mark_err) = self.fail(&job, &err).await {
                                        tracing::error!(error = %mark_err, "failed to mark job failed");
                                    }
                                }
                            },
                            None => {
                                tracing::error!(kind = %job.kind.as_str(), "no handler registered for job kind");
                                if let Err(err) = self
                                    .fail(&job, &AppError::validation_failed("job.no_handler"))
                                    .await
                                {
                                    tracing::error!(error = %err, "failed to mark job failed");
                                }
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::error!(error = %err, "job claim failed");
                        break;
                    }
                }
            }
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct JobRow {
    id: String,
    kind: String,
    payload: String,
    status: String,
    attempts: i64,
    created_at: i64,
    updated_at: i64,
}

impl JobRow {
    fn into_job(self) -> AppResult<Job> {
        let payload: Value = serde_json::from_str(&self.payload)?;
        Ok(Job {
            id: self.id,
            kind: JobKind::from_db_value(&self.kind)?,
            payload,
            status: JobStatus::from_db_value(&self.status)?,
            attempts: u32::try_from(self.attempts).unwrap_or(0),
            created_at_ms: self.created_at,
            updated_at_ms: self.updated_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip_through_their_stored_strings() {
        for kind in JobKind::all() {
            assert_eq!(JobKind::from_db_value(kind.as_str()).expect("kind"), kind);
        }
        assert!(JobKind::from_db_value("teleport").is_err());
    }

    #[test]
    fn statuses_round_trip_through_their_stored_strings() {
        for (value, expected) in [
            ("pending", JobStatus::Pending),
            ("running", JobStatus::Running),
            ("completed", JobStatus::Completed),
            ("failed", JobStatus::Failed),
        ] {
            assert_eq!(JobStatus::from_db_value(value).expect("status"), expected);
            assert_eq!(expected.as_str(), value);
        }
    }

    #[tokio::test]
    async fn run_blocking_returns_the_closure_result() {
        let result = run_blocking(|| Ok::<u32, AppError>(7))
            .await
            .expect("blocking");
        assert_eq!(result, 7);
    }
}
