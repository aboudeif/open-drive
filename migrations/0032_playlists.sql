-- 0032_playlists: user-created music playlists (review-fix round,
-- item 7e). A playlist is a minimal ordered collection of files
-- owned by one user; there is no other playlist semantics (no
-- sharing, no collaborative editing, no smart rules). `position`
-- orders the files inside one playlist; adding a file that is
-- already in the playlist keeps its original position (the
-- endpoint re-adds idempotently). Both tables cascade: deleting a
-- playlist removes its items, deleting a file removes it from every
-- playlist.
CREATE TABLE IF NOT EXISTS playlists (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS playlist_items (
    playlist_id TEXT NOT NULL REFERENCES playlists (id) ON DELETE CASCADE,
    file_id TEXT NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    PRIMARY KEY (playlist_id, file_id)
);

CREATE INDEX IF NOT EXISTS idx_playlist_items_order
    ON playlist_items (playlist_id, position);
CREATE INDEX IF NOT EXISTS idx_playlists_owner
    ON playlists (owner_id, created_at DESC);
