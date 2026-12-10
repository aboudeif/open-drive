-- no-transaction
-- 0028_notifications_share_granted: the `share.granted` notification
-- kind (FL-22 "final look") plus folder targets for it.
--
-- What changes:
-- * The `kind` CHECK gains `'share.granted'` (the stored string is
--   the contract; NOTIFICATION_KINDS in
--   crates/core/src/services/notifications.rs mirrors this list).
-- * `file_id` becomes nullable and a `folder_id` column is added:
--   a share grant can target a folder, and a folder id cannot live
--   in `file_id` (it references `files`). Exactly one of the two is
--   set. Comment notifications keep `file_id` set and `folder_id`
--   NULL, so existing rows migrate unchanged.
--
-- How it runs (read this before touching it): SQLite has no
-- `ALTER CHECK`, so the table is rebuilt following the documented
-- procedure (sqlite.org/lang_altertable.html, "Making Other Kinds
-- Of Table Schema Changes"), as migrations 0020/0023/0025 did:
-- create the new table, copy the rows, drop the old table, rename.
-- The `-- no-transaction` marker + `PRAGMA foreign_keys=OFF/ON`
-- follow the same pattern. No table references `notifications`, so
-- no FK is touched — the pragma is kept for uniformity with the
-- other rebuilds. The explicit `BEGIN`/`COMMIT` keeps the rebuild
-- itself atomic.
PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE notifications_new (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind TEXT NOT NULL
        CHECK (kind IN ('comment.reply', 'comment.mention', 'comment.top_level', 'share.granted')),
    file_id TEXT REFERENCES files (id) ON DELETE CASCADE,
    folder_id TEXT REFERENCES folders (id) ON DELETE CASCADE,
    comment_id TEXT REFERENCES comments (id) ON DELETE CASCADE,
    is_read INTEGER NOT NULL DEFAULT 0 CHECK (is_read IN (0, 1)),
    created_at INTEGER NOT NULL,
    CHECK ((file_id IS NULL) != (folder_id IS NULL))
);

INSERT INTO notifications_new (id, user_id, kind, file_id, folder_id, comment_id, is_read, created_at)
SELECT id, user_id, kind, file_id, NULL, comment_id, is_read, created_at
FROM notifications;

DROP TABLE notifications;
ALTER TABLE notifications_new RENAME TO notifications;

CREATE INDEX IF NOT EXISTS idx_notifications_user_created
    ON notifications (user_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_notifications_user_unread
    ON notifications (user_id, is_read, created_at DESC);

COMMIT;

PRAGMA foreign_keys = ON;
