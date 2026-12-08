-- 0013_stream5_notifications: in-app notifications (FR-M6).
-- One row per notification event: a reply to your comment, an @mention
-- of you, or a new top-level comment on a file you own or collaborate on.
-- Email/push are post-MVP. A notification never grants access: rows are
-- only written for users who already have access to the file (enforced
-- in the comments service, FR-M2).
-- `kind` values are data: see NOTIFICATION_KINDS in
-- crates/core/src/services/notifications.rs.
CREATE TABLE IF NOT EXISTS notifications (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind TEXT NOT NULL
        CHECK (kind IN ('comment.reply', 'comment.mention', 'comment.top_level')),
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    comment_id TEXT REFERENCES comments (id) ON DELETE CASCADE,
    is_read INTEGER NOT NULL DEFAULT 0 CHECK (is_read IN (0, 1)),
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_notifications_user_created
    ON notifications (user_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_notifications_user_unread
    ON notifications (user_id, is_read, created_at DESC);
