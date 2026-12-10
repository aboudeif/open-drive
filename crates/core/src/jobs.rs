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
//! Retries (Phase 2 item 2.7) use exponential backoff, not immediate
//! retry: a failed attempt schedules the next try
//! [`backoff_delay_secs`] seconds later (`next_retry_at`), and the
//! worker only claims jobs that are due. A job that exhausts
//! [`JOB_MAX_ATTEMPTS`] moves to the dead-letter state `dead`
//! (never claimed again); its last failure is stored as the stable
//! message key in `last_error` and logged server-side. Status
//! vocabulary: `pending` (queued) / `running` / `failed` (retry
//! scheduled) / `dead` / `completed`. Jobs carry an optional
//! `owner_id` so a caller can see the status of their own jobs
//! (`get_job_for_user`, `list_jobs_for_user`); system jobs have no
//! owner and are never exposed through the API.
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

use crate::config::{
    JOB_MAX_ATTEMPTS, JOB_POLL_INTERVAL_SECS, JOB_RETRY_BACKOFF_MULTIPLIER,
    JOB_RETRY_BASE_DELAY_SECS, JOB_RETRY_MAX_DELAY_SECS, MILLIS_PER_SECOND, PAGE_OVERFETCH_ROWS,
};
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::services::Actor;
use crate::types::{Cursor, Id, Page, SortOrder};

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
    /// Permanently delete trashed items past the retention window
    /// (FL-25 "final look").
    PurgeTrash,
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
            Self::PurgeTrash => "purge_trash",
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
            "purge_trash" => Ok(Self::PurgeTrash),
            _ => Err(AppError::validation_failed("job.unknown_kind")),
        }
    }

    /// All kinds, for tests and admin tooling.
    pub fn all() -> [JobKind; 8] {
        [
            Self::Compress,
            Self::ExtractText,
            Self::Thumbnails,
            Self::PruneVersions,
            Self::GcBlobs,
            Self::ArchiveLog,
            Self::PruneThumbnails,
            Self::PurgeTrash,
        ]
    }
}

/// Lifecycle of a job row. `Failed` means a retry is scheduled (see
/// `next_retry_at`); `Dead` is the dead-letter state — retries
/// exhausted, never claimed again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Dead,
}

impl JobStatus {
    /// The stored string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Dead => "dead",
        }
    }

    /// Parse a stored string.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "dead" => Ok(Self::Dead),
            _ => Err(AppError::validation_failed("job.unknown_status")),
        }
    }
}

/// Backoff delay in seconds before a job that has failed `attempts`
/// times may be retried: `min(30 · 2^(attempts−1), 1800)` — 30 s after
/// the first failure, 60 s after the second, capped at 30 min.
/// Saturating arithmetic, so a large attempt count clamps at the cap
/// instead of overflowing.
pub fn backoff_delay_secs(attempts: u32) -> u64 {
    let mut delay = JOB_RETRY_BASE_DELAY_SECS;
    for _ in 1..attempts {
        delay = delay
            .saturating_mul(JOB_RETRY_BACKOFF_MULTIPLIER)
            .min(JOB_RETRY_MAX_DELAY_SECS);
    }
    delay.min(JOB_RETRY_MAX_DELAY_SECS)
}

/// One job row, as read back from the database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub kind: JobKind,
    pub payload: Value,
    /// The user the job's work belongs to, if any. System jobs
    /// (`prune_versions`, `gc_blobs`, `archive_log`,
    /// `prune_thumbnails`) have no owner (`None`).
    pub owner_id: Option<String>,
    pub status: JobStatus,
    pub attempts: u32,
    /// The attempt bound stored on the row (agrees with
    /// [`JOB_MAX_ATTEMPTS`]; see migration 0012).
    pub max_attempts: u32,
    /// Epoch-ms when a failed job may be claimed again; `None` for a
    /// fresh `pending` job, a `running` job, and a `dead` job.
    pub next_retry_at_ms: Option<i64>,
    /// Stable message key of the last failure
    /// (`AppError::message_key()`), never file contents or internal
    /// detail.
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// The API shape of one job (`GET /api/v1/jobs/{id}` and the
/// `GET /api/v1/jobs` list). Epoch-ms throughout; `status` and `kind`
/// are machine values, so no user-facing copy — and no i18n entries
/// — are needed.
#[derive(Debug, Clone, Serialize)]
pub struct JobDto {
    pub id: String,
    pub kind: JobKind,
    pub status: JobStatus,
    pub attempts: u32,
    pub max_attempts: u32,
    pub next_retry_at_ms: Option<i64>,
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl From<&Job> for JobDto {
    fn from(job: &Job) -> Self {
        Self {
            id: job.id.clone(),
            kind: job.kind,
            status: job.status,
            attempts: job.attempts,
            max_attempts: job.max_attempts,
            next_retry_at_ms: job.next_retry_at_ms,
            last_error: job.last_error.clone(),
            created_at_ms: job.created_at_ms,
            updated_at_ms: job.updated_at_ms,
        }
    }
}

/// A handler for one job kind, implemented by the owning service
/// (Stream 6). Handlers receive the full [`Job`] and do the work.
#[async_trait]
pub trait JobHandler: Send + Sync {
    /// The kind this handler serves.
    fn kind(&self) -> JobKind;

    /// Do the work. Returning `Err` marks the attempt failed (and the
    /// job retried with backoff until [`JOB_MAX_ATTEMPTS`], then
    /// dead-lettered).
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

    /// Enqueue a job (status `pending`) and return its id. The job
    /// has no owner — use [`enqueue_owned`](Self::enqueue_owned) for
    /// work that belongs to a user.
    pub async fn enqueue(&self, kind: JobKind, payload: Value) -> AppResult<String> {
        self.enqueue_owned(kind, payload, None).await
    }

    /// Enqueue a job (status `pending`) owned by `owner_id` and return
    /// its id. File jobs pass the uploading user's id; system jobs
    /// pass `None`.
    pub async fn enqueue_owned(
        &self,
        kind: JobKind,
        payload: Value,
        owner_id: Option<&str>,
    ) -> AppResult<String> {
        let id = Id::new().to_string();
        let now_ms = crate::db::now_epoch_ms();
        let payload_json = serde_json::to_string(&payload)?;
        sqlx::query(
            "INSERT INTO jobs (id, kind, payload, owner_id, status, attempts, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'pending', 0, ?, ?)",
        )
        .bind(&id)
        .bind(kind.as_str())
        .bind(payload_json)
        .bind(owner_id)
        .bind(now_ms)
        .bind(now_ms)
        .execute(self.db.pool())
        .await?;
        Ok(id)
    }

    /// Atomically claim the oldest due job: pick its id, then flip it
    /// to `running` only if it is still claimable. A job is claimable
    /// when its status is `pending` or `failed` (retry scheduled) and
    /// it is due — `next_retry_at` is `NULL` or in the past. The
    /// due-filter is in SQL, so a not-yet-due job never blocks due
    /// jobs; ordering is by `COALESCE(next_retry_at, created_at)`,
    /// i.e. earliest retry first, fresh jobs in enqueue order.
    /// Returns `None` when no job is due. The conditional update is
    /// what makes the claim safe if a second worker ever appears.
    /// Claiming clears `next_retry_at`: a `running` job has no
    /// pending retry.
    pub async fn claim_next(&self) -> AppResult<Option<Job>> {
        let now_ms = crate::db::now_epoch_ms();
        let candidate: Option<String> = sqlx::query_scalar(
            "SELECT id FROM jobs WHERE status IN ('pending', 'failed') \
             AND (next_retry_at IS NULL OR next_retry_at <= ?) \
             ORDER BY COALESCE(next_retry_at, created_at) ASC, id ASC LIMIT 1",
        )
        .bind(now_ms)
        .fetch_optional(self.db.pool())
        .await?;
        let Some(id) = candidate else {
            return Ok(None);
        };
        let claimed = sqlx::query(
            "UPDATE jobs SET status = 'running', attempts = attempts + 1, next_retry_at = NULL, updated_at = ? \
             WHERE id = ? AND status IN ('pending', 'failed') \
             AND (next_retry_at IS NULL OR next_retry_at <= ?)",
        )
        .bind(now_ms)
        .bind(&id)
        .bind(now_ms)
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

    /// Record a failed attempt. Below [`JOB_MAX_ATTEMPTS`] the job
    /// returns to `failed` with `next_retry_at` set
    /// [`backoff_delay_secs`] seconds out, so the worker retries it
    /// after the backoff; at the bound it moves to the dead-letter
    /// state `dead` with `next_retry_at` cleared. Only the stable
    /// message key is stored (`last_error`); the full error is logged
    /// server-side, never persisted (it could leak details). The
    /// dead-letter transition is logged as an error with kind, id
    /// and last error — system jobs have no owner, so the log line is
    /// their only visibility.
    pub async fn fail(&self, job: &Job, err: &AppError) -> AppResult<()> {
        let last_error = err.message_key().to_string();
        let now_ms = crate::db::now_epoch_ms();
        if job.attempts >= JOB_MAX_ATTEMPTS {
            tracing::error!(job_id = %job.id, kind = %job.kind.as_str(), error = %last_error, "job exhausted retries, moved to dead letter");
            sqlx::query(
                "UPDATE jobs SET status = 'dead', next_retry_at = NULL, last_error = ?, updated_at = ? \
                 WHERE id = ?",
            )
            .bind(&last_error)
            .bind(now_ms)
            .bind(&job.id)
            .execute(self.db.pool())
            .await?;
        } else {
            let delay_secs = backoff_delay_secs(job.attempts);
            let next_retry_at_ms = now_ms.saturating_add(delay_secs as i64 * MILLIS_PER_SECOND);
            tracing::error!(job_id = %job.id, kind = %job.kind.as_str(), error = %last_error, delay_secs = delay_secs, "job attempt failed, retry scheduled");
            sqlx::query(
                "UPDATE jobs SET status = 'failed', next_retry_at = ?, last_error = ?, updated_at = ? \
                 WHERE id = ?",
            )
            .bind(next_retry_at_ms)
            .bind(&last_error)
            .bind(now_ms)
            .bind(&job.id)
            .execute(self.db.pool())
            .await?;
        }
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

    /// Fetch one job the caller owns (`GET /api/v1/jobs/{id}`). A job
    /// owned by someone else — including an owner-less system job —
    /// is `NotFound`, never a distinguishable error: the endpoint
    /// must not become an existence oracle for other users' jobs.
    pub async fn get_job_for_user(&self, actor: &Actor, job_id: &str) -> AppResult<Job> {
        match self.find_by_id(job_id).await? {
            Some(job) if job.owner_id.as_deref() == Some(actor.user_id.as_str()) => Ok(job),
            _ => Err(AppError::NotFound),
        }
    }

    /// List the caller's own jobs (`GET /api/v1/jobs`), optionally
    /// filtered by `status`, cursor-paginated on `(created_at, id)`
    /// like the own-shares list. Only rows with `owner_id` equal to
    /// the caller are ever returned.
    pub async fn list_jobs_for_user(
        &self,
        actor: &Actor,
        status: Option<JobStatus>,
        page_size: u32,
        order: SortOrder,
        cursor: Option<Cursor>,
    ) -> AppResult<Page<JobDto>> {
        let fetch = i64::from(page_size) + PAGE_OVERFETCH_ROWS;
        let mut query = sqlx::QueryBuilder::new("SELECT * FROM jobs WHERE owner_id = ");
        query.push_bind(&actor.user_id);
        if let Some(status) = status {
            query.push(" AND status = ");
            query.push_bind(status.as_str());
        }
        if let Some(cursor) = &cursor {
            let op = order.keyset_op();
            query.push(" AND (created_at ");
            query.push(op);
            query.push(" ");
            query.push_bind(cursor.created_at_ms);
            query.push(" OR (created_at = ");
            query.push_bind(cursor.created_at_ms);
            query.push(" AND id ");
            query.push(op);
            query.push(" ");
            query.push_bind(&cursor.id);
            query.push("))");
        }
        query.push(" ORDER BY created_at ");
        query.push(order.sql());
        query.push(", id ");
        query.push(order.sql());
        query.push(" LIMIT ");
        query.push_bind(fetch);
        let rows: Vec<JobRow> = query.build_query_as().fetch_all(self.db.pool()).await?;
        let mut items: Vec<JobDto> = Vec::with_capacity(rows.len());
        for row in rows {
            items.push(JobDto::from(&row.into_job()?));
        }
        let has_more = items.len() > page_size as usize;
        items.truncate(page_size as usize);
        let next_page_token = if has_more {
            items.last().map(|item| {
                Cursor {
                    created_at_ms: item.created_at_ms,
                    id: item.id.clone(),
                }
                .encode()
            })
        } else {
            None
        };
        Ok(Page {
            items,
            next_page_token,
        })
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
    owner_id: Option<String>,
    status: String,
    attempts: i64,
    max_attempts: i64,
    next_retry_at: Option<i64>,
    last_error: Option<String>,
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
            owner_id: self.owner_id,
            status: JobStatus::from_db_value(&self.status)?,
            attempts: u32::try_from(self.attempts).unwrap_or(0),
            max_attempts: u32::try_from(self.max_attempts).unwrap_or(JOB_MAX_ATTEMPTS),
            next_retry_at_ms: self.next_retry_at,
            last_error: self.last_error,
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
            ("dead", JobStatus::Dead),
        ] {
            assert_eq!(JobStatus::from_db_value(value).expect("status"), expected);
            assert_eq!(expected.as_str(), value);
        }
    }

    #[test]
    fn backoff_delay_doubles_each_attempt_and_caps_at_thirty_minutes() {
        // Attempt 1 → 30 s, attempt 2 → 60 s, attempt 3 → 120 s; with
        // max 3 attempts the waits actually used are 30 s then 60 s,
        // then dead. A large attempt count clamps at the 1800 s cap
        // instead of overflowing.
        assert_eq!(backoff_delay_secs(1), 30);
        assert_eq!(backoff_delay_secs(2), 60);
        assert_eq!(backoff_delay_secs(3), 120);
        assert_eq!(backoff_delay_secs(4), 240);
        assert_eq!(backoff_delay_secs(100), 1800);
        assert_eq!(backoff_delay_secs(u32::MAX), 1800);
    }

    #[tokio::test]
    async fn run_blocking_returns_the_closure_result() {
        let result = run_blocking(|| Ok::<u32, AppError>(7))
            .await
            .expect("blocking");
        assert_eq!(result, 7);
    }
}
