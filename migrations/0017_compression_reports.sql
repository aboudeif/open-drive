-- 0013_compression_reports: honest per-file compression reporting (FR-C9).
-- One row per (file, version): the preset that ran, the quality/level
-- actually used, original vs compressed size, the resulting mode, and
-- the BLAKE3 hash of the derived compressed blob (NULL when the original
-- was kept). The compressed copy is a derived blob in the blob store; the
-- original version row is untouched (FR-C10, FR-F7: downloads return the
-- original by default). Mode values are the FR-C9 vocabulary:
-- 'lossless' (bit-identical pixels), 'visually_lossless' (pixels changed,
-- difference not visible at normal viewing), 'already_optimized'
-- (saving below COMPRESSION_MIN_SAVING_PERCENT, original kept), 'off'
-- (no compression applied: preset Off, stored-as-is format, or skipped type).
-- details is JSON: structured report parameters (quality, saving, note
-- keys) for the UI to render via locale files -- never free user-facing
-- text (NFR-C2). No secrets are ever stored here (FR-L8).
CREATE TABLE IF NOT EXISTS compression_reports (
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    version_id TEXT NOT NULL REFERENCES versions (id) ON DELETE CASCADE,
    preset TEXT NOT NULL
        CHECK (preset IN ('off', 'lossless', 'balanced', 'maximum')),
    quality INTEGER CHECK (quality IS NULL OR (quality >= 60 AND quality <= 95)),
    png_level INTEGER CHECK (png_level IS NULL OR (png_level >= 0 AND png_level <= 6)),
    original_size_bytes INTEGER NOT NULL CHECK (original_size_bytes >= 0),
    compressed_size_bytes INTEGER NOT NULL CHECK (compressed_size_bytes >= 0),
    compressed_blob_hash TEXT REFERENCES blobs (hash) ON DELETE SET NULL,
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

CREATE INDEX IF NOT EXISTS idx_compression_reports_file
    ON compression_reports (file_id);
CREATE INDEX IF NOT EXISTS idx_compression_reports_blob
    ON compression_reports (compressed_blob_hash);
