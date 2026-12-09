-- no-transaction
-- 0023_blobs_per_user_dedup: per-user dedup (doc 02 FR-V2, decision D-10).
--
-- Before this migration the `blobs` table was keyed by the BLAKE3 hash
-- alone, so two users uploading identical bytes shared one blob row and
-- one refcount. That leaked file existence across users: an upload of
-- bytes another user already stored skipped the write and consumed no
-- quota, which is observable through upload speed. The dedup key is now
-- (owner_id, hash): each user has their own blob rows and refcounts,
-- and the upload path always writes the bytes and always charges quota
-- (see `finalize_upload`), so nothing about another user's files is
-- observable. The physical blob store stays content-addressed by hash
-- (see storage.rs): two owners' rows may point at the same on-disk
-- object, but no path or existence signal ever reaches an API response,
-- and `gc_blobs` only deletes the object once NO owner's row references
-- the hash.
--
-- What changes:
-- * `blobs` is rebuilt with `owner_id` and PRIMARY KEY (owner_id, hash).
--   Refcounts are NOT carried over: they are recomputed from the real
--   references (version rows, plus compression-report rows for derived
--   blobs), which also heals any pre-existing refcount drift.
-- * `versions` gains `owner_id` (backfilled from its file) and its blob
--   reference becomes the composite FOREIGN KEY (owner_id, blob_hash)
--   REFERENCES blobs (owner_id, hash), so a version can never point at
--   another user's blob row.
-- * `compression_reports` gains `owner_id` (backfilled from its file)
--   and its derived-blob reference becomes the composite FOREIGN KEY
--   (owner_id, compressed_blob_hash) REFERENCES blobs (owner_id, hash)
--   ON DELETE SET NULL, preserving the old null-on-GC behaviour. The
--   column is nullable because SET NULL clears it together with the
--   hash when the derived blob is collected.
-- * Blob rows with no references at all (ref_count 0 orphans awaiting
--   GC, or rows whose refcount drifted above their real references)
--   are dropped: nothing points at them, so dropping them is exactly
--   what the next `gc_blobs` run would have done. Their on-disk object
--   (if one exists) is left for the storage-reconciliation job, which
--   does not exist yet (doc 11 gap) — the row, not the file, is the
--   source of truth for downloads.
--
-- How it runs (read this before touching it):
-- * `-- no-transaction` + `PRAGMA foreign_keys=OFF/ON`: table rebuilds
--   cannot run with foreign-key enforcement ON (SQLite refuses to drop
--   a parent table its children still reference), and the pragma is a
--   no-op inside a transaction, so this migration opts out of sqlx's
--   per-migration transaction and toggles enforcement itself. That
--   also makes it work on every migrator path (`Db::connect` and any
--   direct `sqlx::migrate!` use), not just one of them. The final
--   `PRAGMA foreign_keys=ON` restores enforcement on the connection.
-- * Five rebuild steps, in this order, so the schema never holds a
--   malformed foreign key — not even transiently. SQLite validates a
--   foreign key whenever it resolves one (including while dropping an
--   unrelated table), so a child still referencing `blobs (hash)`
--   after `blobs` gains its new key would fail the migration even with
--   enforcement off. Steps 1–2 therefore rebuild the children WITHOUT
--   their blob references first; step 3 rebuilds `blobs`; steps 4–5
--   rebuild the children again WITH the composite references.
-- * Because the migration is not transactional, a failure midway does
--   NOT roll back: the database is left partially rebuilt and sqlx
--   will not re-run the migration. Do NOT retry in place. `Db::connect`
--   writes a point-in-time backup with `VACUUM INTO`
--   (`<db-dir>/backups/pre-migration-<epoch-ms>.db`) before applying
--   any pending migration to a non-empty database: restore that file
--   (it still has the old global-dedup schema) and start over.
PRAGMA foreign_keys=OFF;

-- Step 1: `versions` gains `owner_id`; its blob reference is dropped
-- for now (re-added in step 4) so nothing references `blobs (hash)`
-- while `blobs` changes.
CREATE TABLE versions_new (
    id TEXT PRIMARY KEY,
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    version INTEGER NOT NULL CHECK (version >= 1),
    owner_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    blob_hash TEXT NOT NULL,
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    created_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    is_delete_marker INTEGER NOT NULL DEFAULT 0 CHECK (is_delete_marker IN (0, 1)),
    UNIQUE (file_id, version)
);

INSERT INTO versions_new (id, file_id, version, owner_id, blob_hash, size_bytes, created_by, created_at, is_delete_marker)
SELECT v.id, v.file_id, v.version, f.owner_id, v.blob_hash, v.size_bytes, v.created_by, v.created_at, v.is_delete_marker
FROM versions v JOIN files f ON f.id = v.file_id;

DROP TABLE versions;
ALTER TABLE versions_new RENAME TO versions;

CREATE INDEX IF NOT EXISTS idx_versions_file ON versions (file_id, version);
CREATE INDEX IF NOT EXISTS idx_versions_file_marker ON versions (file_id, is_delete_marker);

-- Step 2: `compression_reports` gains `owner_id`; its derived-blob
-- reference is dropped for now (re-added in step 5).
CREATE TABLE compression_reports_new (
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    version_id TEXT NOT NULL REFERENCES versions (id) ON DELETE CASCADE,
    preset TEXT NOT NULL
        CHECK (preset IN ('off', 'lossless', 'balanced', 'maximum')),
    quality INTEGER CHECK (quality IS NULL OR (quality >= 60 AND quality <= 95)),
    png_level INTEGER CHECK (png_level IS NULL OR (png_level >= 0 AND png_level <= 6)),
    original_size_bytes INTEGER NOT NULL CHECK (original_size_bytes >= 0),
    compressed_size_bytes INTEGER NOT NULL CHECK (compressed_size_bytes >= 0),
    owner_id TEXT REFERENCES users (id) ON DELETE CASCADE,
    compressed_blob_hash TEXT,
    mode TEXT NOT NULL
        CHECK (mode IN ('lossless', 'visually_lossless', 'already_optimized', 'off')),
    metadata_stripped INTEGER NOT NULL DEFAULT 0 CHECK (metadata_stripped IN (0, 1)),
    icc_preserved INTEGER NOT NULL DEFAULT 0 CHECK (icc_preserved IN (0, 1)),
    summary_key TEXT NOT NULL,
    details TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (file_id, version_id)
);

INSERT INTO compression_reports_new (file_id, version_id, preset, quality, png_level, original_size_bytes, compressed_size_bytes, owner_id, compressed_blob_hash, mode, metadata_stripped, icc_preserved, summary_key, details, created_at, updated_at)
SELECT cr.file_id, cr.version_id, cr.preset, cr.quality, cr.png_level, cr.original_size_bytes, cr.compressed_size_bytes, f.owner_id, cr.compressed_blob_hash, cr.mode, cr.metadata_stripped, cr.icc_preserved, cr.summary_key, cr.details, cr.created_at, cr.updated_at
FROM compression_reports cr JOIN files f ON f.id = cr.file_id;

DROP TABLE compression_reports;
ALTER TABLE compression_reports_new RENAME TO compression_reports;

CREATE INDEX IF NOT EXISTS idx_compression_reports_file ON compression_reports (file_id);
CREATE INDEX IF NOT EXISTS idx_compression_reports_blob ON compression_reports (compressed_blob_hash);

-- Step 3: `blobs` is rebuilt with `owner_id` and PRIMARY KEY
-- (owner_id, hash). No table references `blobs` any more (steps 1–2
-- removed the references), so the old table can be dropped.
CREATE TABLE blobs_new (
    owner_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    hash TEXT NOT NULL,
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    ref_count INTEGER NOT NULL DEFAULT 0 CHECK (ref_count >= 0),
    sha256 TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, hash)
);

-- One row per (owner, hash): version references first, derived-blob
-- (compression report) references second. A hash that is both a version
-- blob and a derived blob for the same owner contributes both counts.
INSERT INTO blobs_new (owner_id, hash, size_bytes, ref_count, sha256, created_at)
SELECT owner_id, hash, MAX(size_bytes), SUM(ref_count), MAX(sha256), MAX(created_at)
FROM (
    SELECT f.owner_id AS owner_id, v.blob_hash AS hash, b.size_bytes AS size_bytes,
           COUNT(*) AS ref_count, b.sha256 AS sha256, b.created_at AS created_at
    FROM blobs b
    JOIN versions v ON v.blob_hash = b.hash
    JOIN files f ON f.id = v.file_id
    GROUP BY f.owner_id, v.blob_hash, b.size_bytes, b.sha256, b.created_at
    UNION ALL
    SELECT f.owner_id, cr.compressed_blob_hash, b.size_bytes, COUNT(*), b.sha256, b.created_at
    FROM blobs b
    JOIN compression_reports cr ON cr.compressed_blob_hash = b.hash
    JOIN files f ON f.id = cr.file_id
    GROUP BY f.owner_id, cr.compressed_blob_hash, b.size_bytes, b.sha256, b.created_at
)
GROUP BY owner_id, hash;

DROP TABLE blobs;
ALTER TABLE blobs_new RENAME TO blobs;

CREATE INDEX IF NOT EXISTS idx_blobs_ref_count ON blobs (ref_count);
CREATE INDEX IF NOT EXISTS idx_blobs_created_at ON blobs (created_at);
-- The GC cross-owner check (`gc_blobs`) looks rows up by hash alone.
CREATE INDEX IF NOT EXISTS idx_blobs_hash ON blobs (hash);

-- Step 4: `versions` regains its blob reference, now the composite
-- FOREIGN KEY (owner_id, blob_hash) REFERENCES blobs (owner_id, hash).
CREATE TABLE versions_new (
    id TEXT PRIMARY KEY,
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    version INTEGER NOT NULL CHECK (version >= 1),
    owner_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    blob_hash TEXT NOT NULL,
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    created_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    is_delete_marker INTEGER NOT NULL DEFAULT 0 CHECK (is_delete_marker IN (0, 1)),
    UNIQUE (file_id, version),
    FOREIGN KEY (owner_id, blob_hash) REFERENCES blobs (owner_id, hash)
);

INSERT INTO versions_new (id, file_id, version, owner_id, blob_hash, size_bytes, created_by, created_at, is_delete_marker)
SELECT v.id, v.file_id, v.version, v.owner_id, v.blob_hash, v.size_bytes, v.created_by, v.created_at, v.is_delete_marker
FROM versions v;

DROP TABLE versions;
ALTER TABLE versions_new RENAME TO versions;

CREATE INDEX IF NOT EXISTS idx_versions_file ON versions (file_id, version);
CREATE INDEX IF NOT EXISTS idx_versions_file_marker ON versions (file_id, is_delete_marker);

-- Step 5: `compression_reports` regains its derived-blob reference,
-- now the composite FOREIGN KEY (owner_id, compressed_blob_hash)
-- REFERENCES blobs (owner_id, hash) ON DELETE SET NULL.
CREATE TABLE compression_reports_new (
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    version_id TEXT NOT NULL REFERENCES versions (id) ON DELETE CASCADE,
    preset TEXT NOT NULL
        CHECK (preset IN ('off', 'lossless', 'balanced', 'maximum')),
    quality INTEGER CHECK (quality IS NULL OR (quality >= 60 AND quality <= 95)),
    png_level INTEGER CHECK (png_level IS NULL OR (png_level >= 0 AND png_level <= 6)),
    original_size_bytes INTEGER NOT NULL CHECK (original_size_bytes >= 0),
    compressed_size_bytes INTEGER NOT NULL CHECK (compressed_size_bytes >= 0),
    owner_id TEXT REFERENCES users (id) ON DELETE CASCADE,
    compressed_blob_hash TEXT,
    mode TEXT NOT NULL
        CHECK (mode IN ('lossless', 'visually_lossless', 'already_optimized', 'off')),
    metadata_stripped INTEGER NOT NULL DEFAULT 0 CHECK (metadata_stripped IN (0, 1)),
    icc_preserved INTEGER NOT NULL DEFAULT 0 CHECK (icc_preserved IN (0, 1)),
    summary_key TEXT NOT NULL,
    details TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (file_id, version_id),
    FOREIGN KEY (owner_id, compressed_blob_hash) REFERENCES blobs (owner_id, hash) ON DELETE SET NULL
);

INSERT INTO compression_reports_new (file_id, version_id, preset, quality, png_level, original_size_bytes, compressed_size_bytes, owner_id, compressed_blob_hash, mode, metadata_stripped, icc_preserved, summary_key, details, created_at, updated_at)
SELECT cr.file_id, cr.version_id, cr.preset, cr.quality, cr.png_level, cr.original_size_bytes, cr.compressed_size_bytes, cr.owner_id, cr.compressed_blob_hash, cr.mode, cr.metadata_stripped, cr.icc_preserved, cr.summary_key, cr.details, cr.created_at, cr.updated_at
FROM compression_reports cr;

DROP TABLE compression_reports;
ALTER TABLE compression_reports_new RENAME TO compression_reports;

CREATE INDEX IF NOT EXISTS idx_compression_reports_file ON compression_reports (file_id);
CREATE INDEX IF NOT EXISTS idx_compression_reports_blob ON compression_reports (compressed_blob_hash);

PRAGMA foreign_keys=ON;
