-- 0005_versions: one immutable row per content version (FR-V1).
-- A version is a pointer to a blob; restoring points the file back at it.
CREATE TABLE IF NOT EXISTS versions (
    id TEXT PRIMARY KEY,
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    version INTEGER NOT NULL CHECK (version >= 1),
    blob_hash TEXT NOT NULL REFERENCES blobs (hash),
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    created_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (file_id, version)
);

CREATE INDEX IF NOT EXISTS idx_versions_file ON versions (file_id, version);

-- files.current_version_id: added here (after versions exists) because
-- files and versions reference each other. SQLite records the REFERENCES
-- clause on an ADD COLUMN, so the FK is enforced from this point on.
ALTER TABLE files ADD COLUMN current_version_id TEXT REFERENCES versions (id) ON DELETE SET NULL;

CREATE INDEX IF NOT EXISTS idx_files_current_version ON files (current_version_id);
