-- no-transaction
-- 0020_files_category_video: widen the `files.category` CHECK to
-- admit `video` (v0.2.0: Video category added at Abdullah's request,
-- overriding doc 02 FR-D7 which excluded video from the 0.1.0 MVP).
--
-- SQLite has no `ALTER CHECK`, so the table is rebuilt following the
-- documented SQLite procedure (sqlite.org/lang_altertable.html,
-- "Making Other Kinds Of Table Schema Changes"): create the new table,
-- copy the rows, drop the old table, rename. The new definition is
-- byte-identical to the old one (0004 + 0005 `current_version_id` +
-- 0016 `metadata_version`) except for the CHECK list.
--
-- `-- no-transaction` (first line) is REQUIRED: sqlx runs migrations
-- in a transaction by default, and `PRAGMA foreign_keys` is a no-op
-- inside a transaction. With foreign keys enforced (the app opens
-- connections with `foreign_keys = ON`, see `db.rs`), dropping `files`
-- would fail — six tables reference it (`versions`, `comments`,
-- `comment_mentions`, `shares`, `notifications`,
-- `compression_reports`, plus `uploads.file_id`) — or worse, cascade.
-- The marker makes sqlx run this file outside its transaction, so the
-- pragma takes effect; the explicit `BEGIN`/`COMMIT` below keeps the
-- rebuild itself atomic. If the pinned sqlx ever stops honouring the
-- marker for SQLite, this migration fails loudly at startup (the DROP
-- errors) instead of corrupting data — that is the intended failure
-- mode, and CI's migration run is the check.
--
-- Dropping `files` also drops its indexes and its FTS sync triggers,
-- so all of them are recreated below, and `files_fts` is backfilled:
-- the copy gives rows new rowids, and the FTS table keys by rowid, so
-- the old index entries would point at the wrong files. The backfill
-- is the same statement migration 0018 used.

PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE files_new (
    id TEXT PRIMARY KEY,
    folder_id TEXT NOT NULL REFERENCES folders (id) ON DELETE CASCADE,
    owner_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    detected_mime TEXT,
    extension_mime TEXT,
    category TEXT NOT NULL DEFAULT 'other'
        CHECK (category IN ('image', 'audio', 'video', 'other')),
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
    search_content TEXT NOT NULL DEFAULT '',
    search_indexed INTEGER NOT NULL DEFAULT 0 CHECK (search_indexed IN (0, 1)),
    extracted_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    current_version_id TEXT REFERENCES versions (id) ON DELETE SET NULL,
    metadata_version INTEGER NOT NULL DEFAULT 1 CHECK (metadata_version >= 1),
    CHECK (name <> '')
);

INSERT INTO files_new (
    id, folder_id, owner_id, name, detected_mime, extension_mime,
    category, mime_mismatch, width, height, duration_secs, artist,
    album, title, track_no, date_taken, has_gps, is_deleted,
    deleted_at, search_content, search_indexed, extracted_at,
    created_at, updated_at, current_version_id, metadata_version
)
SELECT
    id, folder_id, owner_id, name, detected_mime, extension_mime,
    category, mime_mismatch, width, height, duration_secs, artist,
    album, title, track_no, date_taken, has_gps, is_deleted,
    deleted_at, search_content, search_indexed, extracted_at,
    created_at, updated_at, current_version_id, metadata_version
FROM files;

DROP TABLE files;

ALTER TABLE files_new RENAME TO files;

CREATE INDEX IF NOT EXISTS idx_files_folder ON files (folder_id, created_at);
CREATE INDEX IF NOT EXISTS idx_files_owner ON files (owner_id, created_at);
CREATE INDEX IF NOT EXISTS idx_files_owner_category ON files (owner_id, category);
CREATE INDEX IF NOT EXISTS idx_files_owner_deleted ON files (owner_id, is_deleted);
CREATE INDEX IF NOT EXISTS idx_files_name ON files (owner_id, name);
CREATE INDEX IF NOT EXISTS idx_files_current_version ON files (current_version_id);

-- FTS sync triggers, verbatim from migration 0018 (stored-content
-- table: plain DELETE, not the `'delete'` special command).
CREATE TRIGGER IF NOT EXISTS files_fts_insert
AFTER INSERT ON files
BEGIN
    INSERT INTO files_fts(rowid, name, content)
    VALUES (NEW.rowid, NEW.name, NEW.search_content);
END;

CREATE TRIGGER IF NOT EXISTS files_fts_update
AFTER UPDATE OF name, search_content ON files
BEGIN
    DELETE FROM files_fts WHERE rowid = OLD.rowid;
    INSERT INTO files_fts(rowid, name, content)
    VALUES (NEW.rowid, NEW.name, NEW.search_content);
END;

CREATE TRIGGER IF NOT EXISTS files_fts_delete
AFTER DELETE ON files
BEGIN
    DELETE FROM files_fts WHERE rowid = OLD.rowid;
END;

-- Rebuild the FTS index against the new rowids (see header note).
DELETE FROM files_fts;
INSERT INTO files_fts(rowid, name, content)
SELECT rowid, name, search_content FROM files;

COMMIT;

PRAGMA foreign_keys = ON;

-- Must return zero rows: any row is a child whose parent vanished in
-- the rebuild. sqlx ignores the result rows; CI's migration check must
-- run this pragma separately and assert it is empty.
PRAGMA foreign_key_check;
