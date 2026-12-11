-- 0034_activity_upload_dedup: collapse duplicate `file.uploaded`
-- events and stop new ones (review-fix round, item 4a).
--
-- Root cause: a retried final tus PATCH re-ran `finalize_upload`
-- (the `processing` transition was unconditional), logging a second
-- `file.uploaded` event for the same version. The re-finalize guard
-- in `tus.rs` now claims the transition with a compare-and-set, so
-- no second finalize can run; this migration cleans up rows that
-- already exist and adds a database backstop.
--
-- Collapse rule (keep the earliest row, `MIN(seq)`, per group):
-- * rows sharing (file_id, event_type, version_id) with a non-NULL
--   version_id — one upload event per version; a re-finalize of the
--   same version is the duplicate by definition, whatever
--   `occurred_at` the retry carried;
-- * rows sharing (file_id, event_type, occurred_at) with a NULL
--   version_id — the same-millisecond duplicate shape for events
--   that carry no version.
-- Two legitimate uploads of the same file in the same millisecond
-- have DIFFERENT version_ids, so neither rule deletes a real event.
--
-- The DELETE runs with the append-only trigger dropped (the one
-- sanctioned delete pattern, as in the activity archiver) and the
-- trigger is recreated afterwards with the exact text from
-- migration 0007 / `ACTIVITY_NO_DELETE_TRIGGER_SQL`. The partial
-- unique index is the backstop: a second `file.uploaded` for the
-- same version can never be inserted again (a retried finalize
-- that reached the audit insert would fail its transaction instead
-- of logging a duplicate).
DROP TRIGGER IF EXISTS activity_events_no_delete;

DELETE FROM activity_events
WHERE event_type = 'file.uploaded'
  AND file_id IS NOT NULL
  AND version_id IS NOT NULL
  AND seq NOT IN (
      SELECT MIN(seq)
      FROM activity_events
      WHERE event_type = 'file.uploaded'
        AND file_id IS NOT NULL
        AND version_id IS NOT NULL
      GROUP BY file_id, event_type, version_id
  );

DELETE FROM activity_events
WHERE event_type = 'file.uploaded'
  AND file_id IS NOT NULL
  AND version_id IS NULL
  AND seq NOT IN (
      SELECT MIN(seq)
      FROM activity_events
      WHERE event_type = 'file.uploaded'
        AND file_id IS NOT NULL
        AND version_id IS NULL
      GROUP BY file_id, event_type, occurred_at
  );

CREATE TRIGGER activity_events_no_delete
    BEFORE DELETE ON activity_events
    BEGIN
        SELECT RAISE(ABORT, 'activity_events is append-only');
    END;

CREATE UNIQUE INDEX IF NOT EXISTS idx_activity_upload_version_unique
    ON activity_events (file_id, event_type, version_id)
    WHERE event_type = 'file.uploaded' AND version_id IS NOT NULL;
