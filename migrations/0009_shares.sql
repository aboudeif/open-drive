-- 0009_shares: share links (FR-S1, FR-S2, FR-S5).
-- One link targets exactly one file OR one folder (never both, never none).
-- Tokens are random and unguessable; passwords are argon2 hashes.
CREATE TABLE IF NOT EXISTS shares (
    id TEXT PRIMARY KEY,
    token TEXT NOT NULL UNIQUE,
    file_id TEXT REFERENCES files (id) ON DELETE CASCADE,
    folder_id TEXT REFERENCES folders (id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'viewer'
        CHECK (role IN ('viewer', 'editor', 'uploader')),
    password_hash TEXT,
    expires_at INTEGER,
    download_limit INTEGER,
    download_count INTEGER NOT NULL DEFAULT 0 CHECK (download_count >= 0),
    hide_download INTEGER NOT NULL DEFAULT 0 CHECK (hide_download IN (0, 1)),
    label TEXT,
    created_by TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    revoked_at INTEGER,
    created_at INTEGER NOT NULL,
    CHECK ((file_id IS NULL) != (folder_id IS NULL))
);

CREATE INDEX IF NOT EXISTS idx_shares_token ON shares (token);
CREATE INDEX IF NOT EXISTS idx_shares_file ON shares (file_id);
CREATE INDEX IF NOT EXISTS idx_shares_folder ON shares (folder_id);
CREATE INDEX IF NOT EXISTS idx_shares_created_by ON shares (created_by);
