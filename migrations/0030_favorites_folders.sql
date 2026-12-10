-- no-transaction
-- 0030_favorites_folders: folder favorites (FL-44).
--
-- What changes:
-- * `favorites` gains a nullable `folder_id` column (references
--   `folders`); exactly one of `file_id` / `folder_id` is set (CHECK).
-- * Uniqueness is enforced by two PARTIAL unique indexes, not by the
--   primary key: SQLite treats NULL as distinct in a UNIQUE
--   constraint, so a PK over `(user_id, file_id, folder_id)` would
--   allow duplicate `(user, NULL, folder)` rows. The partial indexes
--   make `INSERT OR IGNORE` idempotent per target, as before.
--
-- How it runs (read this before touching it): SQLite has no
-- `ALTER CHECK`, so the table is rebuilt following the documented
-- procedure (sqlite.org/lang_altertable.html, "Making Other Kinds
-- Of Table Schema Changes"), as migrations 0020/0023/0025/0028 did:
-- create the new table, copy the rows, drop the old table, rename.
-- The `-- no-transaction` marker + `PRAGMA foreign_keys=OFF/ON`
-- follow the same pattern. The explicit `BEGIN`/`COMMIT` keeps the
-- rebuild itself atomic.
PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE favorites_new (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    file_id TEXT REFERENCES files (id) ON DELETE CASCADE,
    folder_id TEXT REFERENCES folders (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    CHECK ((file_id IS NULL) != (folder_id IS NULL))
);

INSERT INTO favorites_new (user_id, file_id, folder_id, created_at)
SELECT user_id, file_id, NULL, created_at
FROM favorites;

DROP TABLE favorites;
ALTER TABLE favorites_new RENAME TO favorites;

CREATE UNIQUE INDEX IF NOT EXISTS idx_favorites_user_file
    ON favorites (user_id, file_id) WHERE file_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_favorites_user_folder
    ON favorites (user_id, folder_id) WHERE folder_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_favorites_user_created
    ON favorites (user_id, created_at DESC, file_id DESC);

COMMIT;

PRAGMA foreign_keys = ON;
