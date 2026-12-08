-- The promoted file of a completed tus upload, so `GET /v1/uploads/{id}`
-- can report it (and the frontend's completion poll can find the file).
ALTER TABLE uploads ADD COLUMN file_id TEXT REFERENCES files (id) ON DELETE SET NULL;
