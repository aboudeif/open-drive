-- 0010_api_keys: scoped API keys (FR-E3, FR-E7).
-- Keys are stored hashed and shown only once at creation.
-- scopes: comma-separated, e.g. 'files:read,files:write,shares:create'.
-- origins: comma-separated CORS allow-list for this key.
CREATE TABLE IF NOT EXISTS api_keys (
    id TEXT PRIMARY KEY,
    key_hash TEXT NOT NULL,
    owner_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    scopes TEXT NOT NULL DEFAULT '',
    root_folder_id TEXT REFERENCES folders (id) ON DELETE SET NULL,
    origins TEXT NOT NULL DEFAULT '',
    revoked_at INTEGER,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
);

CREATE INDEX IF NOT EXISTS idx_api_keys_owner ON api_keys (owner_id);
CREATE INDEX IF NOT EXISTS idx_api_keys_hash ON api_keys (key_hash);
