-- 0012_jobs: durable background jobs (FR-C8, FR-V3, FR-L7).
-- Survives restarts; the worker claims pending jobs and tracks attempts.
-- max_attempts defaults to the JOB_MAX_ATTEMPTS constant (3) in config.rs.
CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL
        CHECK (kind IN ('compress', 'extract_text', 'thumbnails', 'prune_versions', 'gc_blobs', 'archive_log')),
    payload TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'running', 'completed', 'failed')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts INTEGER NOT NULL DEFAULT 3 CHECK (max_attempts >= 1),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_jobs_pending ON jobs (status, created_at);
CREATE INDEX IF NOT EXISTS idx_jobs_kind ON jobs (kind, status);
