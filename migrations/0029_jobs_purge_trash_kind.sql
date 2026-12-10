-- no-transaction
-- 0029_jobs_purge_trash_kind: the `purge_trash` background job kind
-- (FL-25 "final look"). The `kind` CHECK gains `'purge_trash'`:
-- migration 0025 constrained `kind` to seven values, but the hourly
-- maintenance loop enqueues a `purge_trash` job — every such enqueue
-- would fail with a CHECK violation and the auto-purge would never run.
--
-- How it runs (read this before touching it): SQLite has no
-- `ALTER CHECK`, so the table is rebuilt following the documented
-- procedure (sqlite.org/lang_altertable.html, "Making Other Kinds
-- Of Table Schema Changes"), as migrations 0020/0023/0025 did:
-- create the new table, copy the rows, drop the old table, rename.
-- The `-- no-transaction` marker + `PRAGMA foreign_keys=OFF/ON`
-- follow the same pattern (no table references `jobs`, and `jobs`
-- references no table, so no FK is touched — the pragma is kept
-- for uniformity with the other rebuilds). The explicit
-- `BEGIN`/`COMMIT` keeps the rebuild itself atomic.
PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE jobs_new (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL
        CHECK (kind IN ('compress', 'extract_text', 'thumbnails', 'prune_versions', 'gc_blobs', 'archive_log', 'prune_thumbnails', 'purge_trash')),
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
SELECT id, kind, payload, owner_id, status, attempts, max_attempts, next_retry_at, last_error, created_at, updated_at
FROM jobs;

DROP TABLE jobs;
ALTER TABLE jobs_new RENAME TO jobs;

CREATE INDEX IF NOT EXISTS idx_jobs_claim ON jobs (status, next_retry_at);
CREATE INDEX IF NOT EXISTS idx_jobs_owner_status ON jobs (owner_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_jobs_kind ON jobs (kind, status);

COMMIT;

PRAGMA foreign_keys = ON;
