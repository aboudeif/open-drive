-- 0027_notification_preferences: per-kind notification toggles
-- (FL-34 "final look"). One row per (user, kind) the user has
-- explicitly set; the absence of a row means the kind is enabled
-- (the default). Kinds are validated in code against
-- NOTIFICATION_KINDS (crates/core/src/services/notifications.rs),
-- so no CHECK mirrors the list here — a new kind must not need a
-- table rebuild to become toggleable. Sync stays dropped; no
-- Advanced content.
CREATE TABLE IF NOT EXISTS notification_preferences (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, kind)
);

CREATE INDEX IF NOT EXISTS idx_notification_preferences_user
    ON notification_preferences (user_id);
