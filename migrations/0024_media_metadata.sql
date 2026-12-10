-- 0024_media_metadata: Phase 2 media extraction columns (items 2.2,
-- 2.4, 2.5, 2.9). All additions are nullable or defaulted, so existing
-- rows read back as "unknown" (NULL / 0) rather than fabricated values,
-- and no table rebuild is needed: plain ADD COLUMN statements run
-- inside sqlx's default migration transaction (no `-- no-transaction`
-- marker — only table rebuilds like 0020/0023 use it).
--
-- orientation: EXIF orientation 1-8 (item 2.5). The CHECK mirrors the
-- extraction code, which only stores values in that range.
-- camera: EXIF Make + Model as one string (item 2.5; the camera was
-- extracted then dropped before this migration — persistence restored).
-- codec: video sample-entry fourcc, e.g. "avc1" (item 2.2).
-- has_artwork: embedded audio artwork was extracted and stored as
-- thumbnails (item 2.4). The artwork bytes themselves are never a DB
-- column: they live only in the thumbnail store (derived files).
-- gps_latitude / gps_longitude: EXIF GPS coordinates, decimal degrees
-- (item 2.9, FR-D6). Range CHECKs mirror the extraction code, which
-- discards out-of-range coordinates instead of storing them. The
-- `has_gps` flag (kept for backward compatibility) now means "a
-- usable coordinate pair is stored", not merely "a GPS tag exists".
-- No backfill for existing files: their metadata stays unknown until
-- a re-classification pass (carry-forward, not this migration).
ALTER TABLE files ADD COLUMN orientation INTEGER
    CHECK (orientation IS NULL OR (orientation BETWEEN 1 AND 8));
ALTER TABLE files ADD COLUMN camera TEXT;
ALTER TABLE files ADD COLUMN codec TEXT;
ALTER TABLE files ADD COLUMN has_artwork INTEGER NOT NULL DEFAULT 0
    CHECK (has_artwork IN (0, 1));
ALTER TABLE files ADD COLUMN gps_latitude REAL
    CHECK (gps_latitude IS NULL OR (gps_latitude BETWEEN -90 AND 90));
ALTER TABLE files ADD COLUMN gps_longitude REAL
    CHECK (gps_longitude IS NULL OR (gps_longitude BETWEEN -180 AND 180));
