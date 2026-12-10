-- 0026_grants: recipient-based sharing (FL-20 "final look", decision
-- D-02 APPROVED). A grant gives one user (the grantee) a role on one
-- node (a file or a folder); it is a SEPARATE table from `shares`,
-- which stays link-only. A folder grant covers the whole subtree, with
-- no per-child overrides (v1 rule, recorded in doc 10 §7.9 and in the
-- grants service).
--
-- `node_kind` is 'file' or 'folder'; `node_id` is polymorphic (no FK —
-- it names a row in either `files` or `folders`), so the pair
-- (`node_kind`, `node_id`) is the target. One grant per (node, grantee):
-- re-granting updates the role instead of duplicating the row.
CREATE TABLE IF NOT EXISTS grants (
    id TEXT PRIMARY KEY,
    node_kind TEXT NOT NULL CHECK (node_kind IN ('file', 'folder')),
    node_id TEXT NOT NULL,
    grantee_user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('viewer', 'editor')),
    granted_by TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    UNIQUE (node_kind, node_id, grantee_user_id)
);

CREATE INDEX IF NOT EXISTS idx_grants_grantee ON grants (grantee_user_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_grants_node ON grants (node_kind, node_id);
CREATE INDEX IF NOT EXISTS idx_grants_granted_by ON grants (granted_by, created_at DESC);
