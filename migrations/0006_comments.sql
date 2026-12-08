-- 0006_comments: one-level threaded comments (FR-M1–M5, FR-M7).
-- A reply's parent MUST be a top-level comment; enforced in the API.
-- anchor is opaque JSON (NULL in MVP = file-level comment).
CREATE TABLE IF NOT EXISTS comments (
    id TEXT PRIMARY KEY,
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    parent_comment_id TEXT REFERENCES comments (id) ON DELETE CASCADE,
    author_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    body TEXT NOT NULL,
    anchor TEXT,
    resolved INTEGER NOT NULL DEFAULT 0 CHECK (resolved IN (0, 1)),
    resolved_by_id TEXT REFERENCES users (id) ON DELETE SET NULL,
    resolved_at INTEGER,
    edited_at INTEGER,
    deleted_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_comments_file ON comments (file_id, created_at);
CREATE INDEX IF NOT EXISTS idx_comments_parent ON comments (parent_comment_id);
CREATE INDEX IF NOT EXISTS idx_comments_author ON comments (author_id);

-- Server-side @mention extraction (FR-M2).
CREATE TABLE IF NOT EXISTS comment_mentions (
    comment_id TEXT NOT NULL REFERENCES comments (id) ON DELETE CASCADE,
    mentioned_user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (comment_id, mentioned_user_id)
);

CREATE INDEX IF NOT EXISTS idx_mentions_user ON comment_mentions (mentioned_user_id);

-- Per-user read marker per file (FR-M5).
CREATE TABLE IF NOT EXISTS comment_read_state (
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    last_read_comment_at INTEGER,
    last_read_comment_id TEXT,
    PRIMARY KEY (file_id, user_id)
);
