-- 0013_auth_sessions: server-side web sessions (FR-A2, FR-A3) + a
-- display name for API keys (FR-E3).
--
-- Session storage decision (Stream 2): sessions are rows in this table,
-- NOT tower-sessions. Reasons: (1) logout must revoke server-side, and
-- revoking "all sessions of a user" (password change) is one UPDATE here
-- but has no direct equivalent in tower-sessions' store API; (2) the
-- token hash, owner and expiry live next to the users/api_keys tables so
-- the auth service can enforce them in the same transaction as the audit
-- event (FR-L2, NFR-R1); (3) it avoids adding tower-sessions 0.15.0 +
-- tower-sessions-sqlx-store 0.15.0 (a second sqlx-coupled dependency
-- with its own session table) for a table this small. The cookie holds
-- only the raw random token; only its SHA-256 hash is stored (NFR-S1,
-- same rule as API keys). Expiry is enforced in SQL on every lookup;
-- a sweep for expired rows is a future job-queue item, not a blocker.
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    token_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    revoked_at INTEGER,
    last_used_at INTEGER
);

CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions (user_id);
CREATE INDEX IF NOT EXISTS idx_sessions_token_hash ON sessions (token_hash);
CREATE INDEX IF NOT EXISTS idx_sessions_expires ON sessions (expires_at);

-- api_keys has no display name in migration 0010, so keys are
-- indistinguishable in a list. Added here (Stream 2) so a created key
-- can be labelled by the user; NULL means "unnamed".
ALTER TABLE api_keys ADD COLUMN name TEXT;
