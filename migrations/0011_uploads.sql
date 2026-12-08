-- 0011_uploads: tus upload sessions (FR-F2, FR-E2).
-- Lifecycle: created -> uploading -> processing -> completed | failed | expired.
-- The durable File exists only after processing succeeds.
-- staging_path lives outside the blob store; promotion happens on finish.
CREATE TABLE IF NOT EXISTS uploads (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    folder_id TEXT REFERENCES folders (id) ON DELETE SET NULL,
    filename TEXT NOT NULL,
    upload_length INTEGER NOT NULL CHECK (upload_length >= 0),
    upload_offset INTEGER NOT NULL DEFAULT 0 CHECK (upload_offset >= 0),
    metadata TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'created'
        CHECK (status IN ('created', 'uploading', 'processing', 'completed', 'failed', 'expired')),
    staging_path TEXT NOT NULL,
    idempotency_key TEXT,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    CHECK (upload_offset <= upload_length)
);

CREATE INDEX IF NOT EXISTS idx_uploads_owner ON uploads (owner_id, created_at);
CREATE INDEX IF NOT EXISTS idx_uploads_status_expiry ON uploads (status, expires_at);
CREATE UNIQUE INDEX IF NOT EXISTS idx_uploads_idempotency
    ON uploads (owner_id, idempotency_key) WHERE idempotency_key IS NOT NULL;
