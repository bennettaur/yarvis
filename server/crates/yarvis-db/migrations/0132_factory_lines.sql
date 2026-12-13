-- Every run belongs to a factory line (`factoryLines` in settings.json).
--
-- `line_config` is the line as it was when the run was queued. The run builds
-- with that harness and those repos even if the line is edited or deleted
-- afterwards. Both are null on runs queued before lines existed.
ALTER TABLE factory_runs ADD COLUMN line_id text;
ALTER TABLE factory_runs ADD COLUMN line_config jsonb;

-- Admission counts each line's building runs.
CREATE INDEX factory_runs_line_status_idx ON factory_runs (line_id, status);
