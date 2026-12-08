-- 0008_files_fts: FTS5 search index (FR-Q1).
--
-- Design decision (recorded in COMPLIANCE.md): a *contentless* FTS5
-- table, keyed by the `files` table's own rowid. A `content=files`
-- external-content table is not possible here because the files primary
-- key is TEXT (`id`), while FTS5 external-content rowids must be INTEGER.
-- The extracted text lives in `files.search_content` (the single source
-- of truth); triggers keep the index in sync on insert/update/delete.
-- Ranking is BM25 with the name column weighted 10x over content:
-- `bm25(files_fts, 10.0, 1.0)` (FR-Q1), applied at query time.
CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(
    name,
    content,
    content='',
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
    INSERT INTO files_fts(files_fts, rowid, name, content)
    VALUES ('delete', OLD.rowid, OLD.name, OLD.search_content);
    INSERT INTO files_fts(rowid, name, content)
    VALUES (NEW.rowid, NEW.name, NEW.search_content);
END;

CREATE TRIGGER IF NOT EXISTS files_fts_delete
AFTER DELETE ON files
BEGIN
    INSERT INTO files_fts(files_fts, rowid, name, content)
    VALUES ('delete', OLD.rowid, OLD.name, OLD.search_content);
END;
