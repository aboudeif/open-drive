-- 0003_blobs: content-addressed blobs (doc 03 §4.1).
-- One row per unique file per namespace; BLAKE3 hex is the primary key.
-- sha256 is the optional FR-V5 interoperability column.
CREATE TABLE IF NOT EXISTS blobs (
    hash TEXT PRIMARY KEY,
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    ref_count INTEGER NOT NULL DEFAULT 0 CHECK (ref_count >= 0),
    sha256 TEXT,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_blobs_ref_count ON blobs (ref_count);
CREATE INDEX IF NOT EXISTS idx_blobs_created_at ON blobs (created_at);
