-- 0013_stream5_share_sessions: short-lived sessions minted by a
-- successful share-link unlock (FR-S2, FR-E6).
-- The session token is random (32 bytes, see SHARE_TOKEN_BYTES) and only
-- its SHA-256 hex digest is stored here — the plaintext token is shown
-- once at unlock time and never stored (NFR-S6). A session grants exactly
-- the share link's role and nothing more, and expires after
-- SHARE_SESSION_LIFETIME_SECS. Revoking the share link invalidates its
-- sessions implicitly: session validation always re-checks the share row
-- (revoked / expired / download limit).
CREATE TABLE IF NOT EXISTS share_sessions (
    id TEXT PRIMARY KEY,
    share_id TEXT NOT NULL REFERENCES shares (id) ON DELETE CASCADE,
    session_token_hash TEXT NOT NULL UNIQUE,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_share_sessions_token
    ON share_sessions (session_token_hash);
CREATE INDEX IF NOT EXISTS idx_share_sessions_share
    ON share_sessions (share_id, expires_at);
