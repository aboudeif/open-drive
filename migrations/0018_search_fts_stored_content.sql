-- 0013_search_fts_stored_content: replace the contentless FTS5 table
-- with a stored-content FTS5 table (FR-Q1, doc 04 §3.9).
--
-- Why this migration exists (do not "optimise" it back):
-- migration 0008 created `files_fts` as a CONTENTLESS table
-- (`content=''`). A contentless FTS5 table stores postings only, not the
-- indexed text, so SQLite's `snippet()` and `highlight()` return NULL on
-- it (verified against the SQLite FTS5 documentation and community
-- reports, 2026-12-08). FR-Q1 requires `snippet()`/`highlight()`
-- excerpts, so the index must store the text. This migration drops the
-- contentless table, recreates it as an ordinary (stored-content) FTS5
-- table with the same two columns and the same `unicode61` tokenizer,
-- recreates the three sync triggers, and backfills the index
-- from `files` (the single source of truth for name + search_content).
-- The update/delete triggers are deliberately NOT verbatim copies of
-- migration 0008's: 0008's table was contentless, so its triggers used
-- the FTS5 `'delete'` special INSERT command — but that command only
-- exists for external-content and contentless tables (SQLite FTS5 docs
-- §6.3), and on this stored-content table it raises "SQL logic error"
-- on the first UPDATE/DELETE of a file. The triggers below use a plain
-- `DELETE FROM files_fts WHERE rowid = OLD.rowid` instead, which a
-- stored-content table supports (it re-reads the stored text to drop
-- the postings).
-- Cost: the extracted text is stored twice (once in `files.search_content`,
-- once in the FTS table). That duplication is bounded by
-- TEXT_EXTRACT_CHARS_MAX (1,000,000 chars per file, config.rs) and is the
-- price of working excerpts; the alternative (application-side excerpting)
-- would reimplement `snippet()` in Rust and drift from it.
-- The stored-content table also supports `INSERT INTO files_fts(files_fts)
-- VALUES('rebuild')` for index repair, which a contentless table refuses.
-- Ranking is unchanged: `bm25(files_fts, 10.0, 1.0)` at query time (FR-Q1).

DROP TRIGGER IF EXISTS files_fts_delete;
DROP TRIGGER IF EXISTS files_fts_update;
DROP TRIGGER IF EXISTS files_fts_insert;
DROP TABLE IF EXISTS files_fts;

CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(
    name,
    content,
    tokenize='unicode61'
);

CREATE TRIGGER IF NOT EXISTS files_fts_insert
AFTER INSERT ON files
BEGIN
    INSERT INTO files_fts(rowid, name, content)
    VALUES (NEW.rowid, NEW.name, NEW.search_content);
END;

CREATE TRIGGER IF NOT EXISTS files_fts_update
AFTER UPDATE OF name, search_content ON files
BEGIN
    DELETE FROM files_fts WHERE rowid = OLD.rowid;
    INSERT INTO files_fts(rowid, name, content)
    VALUES (NEW.rowid, NEW.name, NEW.search_content);
END;

CREATE TRIGGER IF NOT EXISTS files_fts_delete
AFTER DELETE ON files
BEGIN
    DELETE FROM files_fts WHERE rowid = OLD.rowid;
END;

-- Backfill: every existing file row gets an index entry. The triggers
-- only fire on future writes, so without this step pre-migration files
-- would be unsearchable.
INSERT INTO files_fts(rowid, name, content)
SELECT rowid, name, search_content FROM files;
