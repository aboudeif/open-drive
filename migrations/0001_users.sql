-- 0001_users: accounts (doc 03 §4.1, adapted to SQLite).
-- TIMESTAMPTZ -> INTEGER Unix epoch milliseconds (UTC).
-- UUID -> TEXT. JSONB -> TEXT (JSON). BOOLEAN -> INTEGER 0/1.
CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    display_name TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'user'
        CHECK (role IN ('user', 'admin')),
    quota_bytes INTEGER,
    compression_preset TEXT NOT NULL DEFAULT 'balanced'
        CHECK (compression_preset IN ('off', 'lossless', 'balanced', 'maximum')),
    settings TEXT NOT NULL DEFAULT '{}',
    -- FR-A5 extension point (passkeys / 2FA, deferred to v0.2).
    passkey_credential TEXT,
    totp_secret TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_users_email ON users (email);
CREATE INDEX IF NOT EXISTS idx_users_role ON users (role);
