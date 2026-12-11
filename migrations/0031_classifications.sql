-- 0031_classifications: content classification (review-fix round,
-- items 2/5/7e) + audio genre (item 7e) + thumbnail status (item 1).
--
-- * `media_classification_lists` holds the editable per-media label
--   lists (deployment-wide, not per-user: a shared file carries one
--   classification, so the lists must mean the same thing to every
--   viewer of that file). The seed rows are the reference defaults
--   (Images: Photos/Screenshots/Wallpapers/Designs/Others; Videos:
--   Movies/Clips/Recordings/Other); the lists are data, never code.
-- * `file_classifications` holds one label per file (`media` is the
--   media type the label belongs to). Existing image/video files are
--   backfilled to the default label (`Others` / `Other`).
-- * `files.genre` stores the audio genre tag (lofty), alongside the
--   existing `artist` / `album` columns.
-- * `files.thumbnail_status` is the thumbnail-ready signal (item 1):
--   `pending` (a thumbnail is due), `ready` (generated), `failed`
--   (the source could not be decoded — it will never appear), `none`
--   (the type has no thumbnail). The thumbnails job is the only
--   writer of `ready` / `failed`; `apply_classification` only moves
--   `none` -> `pending` (or any value -> `none` when the file needs
--   no thumbnail). Existing image / artwork files are backfilled to
--   `pending`; the hourly thumbnail-prune sweep reconciles them to
--   `ready` wherever the thumbnail directory already exists on disk,
--   so the backfill self-corrects within one sweep instead of
--   needing a filesystem scan inside this migration.
CREATE TABLE IF NOT EXISTS media_classification_lists (
    media TEXT PRIMARY KEY CHECK (media IN ('images', 'videos')),
    labels_json TEXT NOT NULL
);

INSERT INTO media_classification_lists (media, labels_json)
VALUES ('images', '["Photos","Screenshots","Wallpapers","Designs","Others"]');
INSERT INTO media_classification_lists (media, labels_json)
VALUES ('videos', '["Movies","Clips","Recordings","Other"]');

CREATE TABLE IF NOT EXISTS file_classifications (
    file_id TEXT PRIMARY KEY REFERENCES files (id) ON DELETE CASCADE,
    media TEXT NOT NULL CHECK (media IN ('images', 'videos')),
    classification TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_file_classifications_media
    ON file_classifications (media, classification);

INSERT OR IGNORE INTO file_classifications (file_id, media, classification)
SELECT id, 'images', 'Others' FROM files WHERE category = 'image';
INSERT OR IGNORE INTO file_classifications (file_id, media, classification)
SELECT id, 'videos', 'Other' FROM files WHERE category = 'video';

ALTER TABLE files ADD COLUMN genre TEXT;
ALTER TABLE files ADD COLUMN thumbnail_status TEXT NOT NULL DEFAULT 'none'
    CHECK (thumbnail_status IN ('pending', 'ready', 'failed', 'none'));

UPDATE files SET thumbnail_status = 'pending'
WHERE category = 'image'
   OR ((category = 'audio' OR category = 'video') AND has_artwork = 1);
