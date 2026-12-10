-- no-transaction
-- 0025_jobs_backoff_dead_letter: job retries with backoff, dead-letter
-- state, and owner scoping (Phase 2 item 2.7).
--
-- What changes:
-- * `owner_id` (nullable): the user the job's work belongs to, so a
--   caller can see the status of their own jobs. Backfilled from the
--   file the job's payload names (`json_extract(payload,
--   '$.file_id')`); system jobs (`prune_versions`, `gc_blobs`,
--   `archive_log`, `prune_thumbnails`) carry no `file_id` in their
--   payload and stay NULL — they have no owner, and remain visible
--   only in server logs (the dead-letter log line).
-- * `next_retry_at` (nullable epoch-ms): when a failed job may be
--   claimed again. NULL for a fresh `pending` job and for a dead job.
-- * `last_error` (nullable): the stable message key of the last
--   failure (`AppError::message_key()`), never file contents or
--   internal detail.
-- * The `kind` CHECK gains `'prune_thumbnails'`: migration 0012
--   constrained `kind` to six values, but the hourly maintenance
--   loop enqueues a `prune_thumbnails` job — every such enqueue
--   failed with a CHECK violation and the orphan-thumbnail sweep
--   never ran as a job. Verified against the 0012 schema before
--   this migration (direct INSERT of a `prune_thumbnails` row
--   fails; `gc_blobs` succeeds).
-- * The `status` CHECK gains `'dead'`: a job that exhausts
--   `JOB_MAX_ATTEMPTS` moves to `dead` instead of lingering as
--   `failed` forever. Status vocabulary is now exactly `pending`
--   (queued) / `running` / `failed` (retry scheduled) / `dead` /
--   `completed`.
-- * Indexes: `idx_jobs_claim (status, next_retry_at)` replaces
--   `idx_jobs_pending (status, created_at)` for the worker's
--   due-filtered claim; `idx_jobs_owner_status (owner_id, status,
--   created_at)` serves the owner-scoped status endpoint.
--   `idx_jobs_kind` is recreated unchanged.
--
-- How it runs (read this before touching it): SQLite has no
-- `ALTER CHECK`, so the table is rebuilt following the documented
-- procedure (sqlite.org/lang_altertable.html, "Making Other Kinds
-- Of Table Schema Changes"), as migrations 0020/0023 did: create
-- the new table, copy the rows, drop the old table, rename. The
-- `-- no-transaction` marker + `PRAGMA foreign_keys=OFF/ON` follow
-- the same pattern (no table references `jobs`, and `jobs`
-- references no table, so no FK is touched — the pragma is kept
-- for uniformity with the other rebuilds). The explicit
-- `BEGIN`/`COMMIT` keeps the rebuild itself atomic. The SQL
-- `max_attempts DEFAULT 3` must stay in sync with
-- `JOB_MAX_ATTEMPTS` in `config.rs` (COMPLIANCE.md §5 note (b)).
PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE jobs_new (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL
        CHECK (kind IN ('compress', 'extract_text', 'thumbnails', 'prune_versions', 'gc_blobs', 'archive_log', 'prune_thumbnails')),
    payload TEXT NOT NULL DEFAULT '{}',
    owner_id TEXT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'running', 'completed', 'failed', 'dead')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts INTEGER NOT NULL DEFAULT 3 CHECK (max_attempts >= 1),
    next_retry_at INTEGER NULL,
    last_error TEXT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

INSERT INTO jobs_new (id, kind, payload, owner_id, status, attempts, max_attempts, next_retry_at, last_error, created_at, updated_at)
SELECT jobs.id, jobs.kind, jobs.payload,
    (SELECT owner_id FROM files WHERE files.id = json_extract(jobs.payload, '$.file_id')),
    jobs.status, jobs.attempts, jobs.max_attempts, NULL, NULL, jobs.created_at, jobs.updated_at
FROM jobs;

DROP TABLE jobs;
ALTER TABLE jobs_new RENAME TO jobs;

CREATE INDEX IF NOT EXISTS idx_jobs_claim ON jobs (status, next_retry_at);
CREATE INDEX IF NOT EXISTS idx_jobs_owner_status ON jobs (owner_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_jobs_kind ON jobs (kind, status);

COMMIT;

PRAGMA foreign_keys = ON;
