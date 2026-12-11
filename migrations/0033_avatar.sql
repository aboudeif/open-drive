-- 0033_avatar: profile picture (review-fix round, item 10). The
-- avatar bytes are NOT stored in this column: they live in the
-- content-addressed blob store like any other blob, and this column
-- holds only the BLAKE3 hash that names them (NULL = no avatar).
-- Keeping bytes out of SQLite follows the verified storage layout
-- (file bytes on disk, metadata in SQLite). Avatar bytes do not
-- count towards the storage quota (quota sums file versions only).
ALTER TABLE users ADD COLUMN avatar_blob_hash TEXT;
