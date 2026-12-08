-- 0013_files_folders_trash: Stream 3 (doc 03 steps 3.3/3.5).
-- Folder trash/restore + optimistic-concurrency version, and S3-style
-- delete-marker versions for trashed files (FR-F6).
--
-- folders.version: optimistic-concurrency counter for folder rename/move
-- (FR-F5 applies to files via versions.version; folders have no version
-- rows, so they carry their own counter, starting at 1, incremented on
-- every rename/move/trash/restore).
-- folders.is_deleted / deleted_at: trash marker for folders (FR-F1/F6).
-- Trash is recursive at the service layer (descendant files/folders are
-- flagged in the same transaction); the columns only mark single rows.
-- versions.is_delete_marker: 1 when the version row is a delete marker
-- (FR-F6: the marker becomes the file's current version). A marker
-- points at the same blob as the previous content version, so it costs
-- one refcount, not one copy. Restoring a version creates a new content
-- version; restoring a trashed file whose current version is a marker
-- creates a new content version pointing back at the pre-trash blob.
ALTER TABLE folders ADD COLUMN is_deleted INTEGER NOT NULL DEFAULT 0 CHECK (is_deleted IN (0, 1));
ALTER TABLE folders ADD COLUMN deleted_at INTEGER;
ALTER TABLE folders ADD COLUMN version INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1);

CREATE INDEX IF NOT EXISTS idx_folders_owner_deleted ON folders (owner_id, is_deleted);

ALTER TABLE versions ADD COLUMN is_delete_marker INTEGER NOT NULL DEFAULT 0 CHECK (is_delete_marker IN (0, 1));

CREATE INDEX IF NOT EXISTS idx_versions_file_marker ON versions (file_id, is_delete_marker);

-- files.metadata_version: optimistic-concurrency counter for file
-- metadata (rename/move/trash/restore, FR-F5). It is deliberately
-- separate from versions.version (the content version): an overwrite
-- bumps the content version but not the metadata version, and a rename
-- bumps the metadata version but not the content version, so the two
-- kinds of change never falsely conflict — and two concurrent renames
-- with the same base_version cannot both win, because the first bumps
-- the counter the second one's conditional UPDATE checks.
ALTER TABLE files ADD COLUMN metadata_version INTEGER NOT NULL DEFAULT 1 CHECK (metadata_version >= 1);
