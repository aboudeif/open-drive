-- 0007_activity_events: ONE append-only audit table (FR-L2–L4, FR-L9).
-- Written in the same transaction as the change, through audit::record
-- only. The application role has INSERT + SELECT only in spirit; the
-- triggers below are the cheap enforcement (FR-L4).
-- file_id deliberately has NO foreign key: the row must survive permanent
-- file deletion (FR-F6/FR-L2); identity survives via the name/path
-- snapshots. version_id likewise has NO foreign key, for the same
-- reason plus a mechanical one: the append-only BEFORE UPDATE trigger
-- below aborts ANY update of this table — including the FK action
-- `ON DELETE SET NULL` on versions, which SQLite implements as an
-- UPDATE of the child row. With the FK in place, deleting any version
-- an event references (permanent file delete, version pruning) fails
-- the whole statement. Events are historical snapshots, so a dangling
-- version_id is acceptable, exactly like file_id.
-- prev_hash / entry_hash exist from day one (nullable in MVP) so
-- hash-chaining can be enabled later without a migration (FR-L9).
CREATE TABLE IF NOT EXISTS activity_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    file_id TEXT,
    event_type TEXT NOT NULL,
    actor_id TEXT,
    actor_kind TEXT NOT NULL CHECK (actor_kind IN ('user', 'system', 'anonymous_link')),
    actor_label TEXT,
    actor_ip TEXT,
    user_agent TEXT,
    occurred_at INTEGER NOT NULL,
    file_name_snapshot TEXT,
    file_path_snapshot TEXT,
    version_id TEXT,
    details TEXT NOT NULL DEFAULT '{}',
    correlation_id TEXT,
    target_type TEXT,
    target_id TEXT,
    outcome TEXT NOT NULL DEFAULT 'success'
        CHECK (outcome IN ('success', 'failure', 'denied')),
    prev_hash TEXT,
    entry_hash TEXT,
    schema_version INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_activity_file_seq ON activity_events (file_id, seq DESC);
CREATE INDEX IF NOT EXISTS idx_activity_actor_time ON activity_events (actor_id, occurred_at);
CREATE INDEX IF NOT EXISTS idx_activity_type_time ON activity_events (event_type, occurred_at);
CREATE INDEX IF NOT EXISTS idx_activity_time ON activity_events (occurred_at);

-- Append-only enforcement (FR-L4): corrections are new events.
CREATE TRIGGER IF NOT EXISTS activity_events_no_update
BEFORE UPDATE ON activity_events
BEGIN
    SELECT RAISE(ABORT, 'activity_events is append-only');
END;

CREATE TRIGGER IF NOT EXISTS activity_events_no_delete
BEFORE DELETE ON activity_events
BEGIN
    SELECT RAISE(ABORT, 'activity_events is append-only');
END;
