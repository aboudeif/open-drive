-- 0004_files: file records (current state; history lives in versions
-- + activity_events). Classification is stored once at upload (FR-D2,
-- FR-D6) and never recomputed on list.
-- current_version_id is added in 0005_versions (circular FK with versions).
CREATE TABLE IF NOT EXISTS files (
    id TEXT PRIMARY KEY,
    folder_id TEXT NOT NULL REFERENCES folders (id) ON DELETE CASCADE,
    owner_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    detected_mime TEXT,
    extension_mime TEXT,
    category TEXT NOT NULL DEFAULT 'other'
        CHECK (category IN ('image', 'audio', 'other')),
    mime_mismatch INTEGER NOT NULL DEFAULT 0 CHECK (mime_mismatch IN (0, 1)),
    width INTEGER,
    height INTEGER,
    duration_secs REAL,
    artist TEXT,
    album TEXT,
    title TEXT,
    track_no INTEGER,
    date_taken INTEGER,
    has_gps INTEGER NOT NULL DEFAULT 0 CHECK (has_gps IN (0, 1)),
    is_deleted INTEGER NOT NULL DEFAULT 0 CHECK (is_deleted IN (0, 1)),
    deleted_at INTEGER,
    -- Extracted text for FTS5 (FR-Q2); empty until the extraction job runs.
    search_content TEXT NOT NULL DEFAULT '',
    -- 0 = not indexed yet (extraction failed or pending), 1 = indexed.
    search_indexed INTEGER NOT NULL DEFAULT 0 CHECK (search_indexed IN (0, 1)),
    extracted_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    CHECK (name <> '')
);

CREATE INDEX IF NOT EXISTS idx_files_folder ON files (folder_id, created_at);
CREATE INDEX IF NOT EXISTS idx_files_owner ON files (owner_id, created_at);
CREATE INDEX IF NOT EXISTS idx_files_owner_category ON files (owner_id, category);
CREATE INDEX IF NOT EXISTS idx_files_owner_deleted ON files (owner_id, is_deleted);
CREATE INDEX IF NOT EXISTS idx_files_name ON files (owner_id, name);
