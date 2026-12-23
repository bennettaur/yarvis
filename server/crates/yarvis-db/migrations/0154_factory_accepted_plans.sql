-- A build the user started by accepting a shaping run's plan. It is queued
-- with the criteria they accepted, so nothing asks about those again.
ALTER TABLE factory_runs
    ADD COLUMN shaping_run_id uuid REFERENCES factory_shaping_runs(id) ON DELETE SET NULL,
    -- Cleared when the user sends the criteria back to be rewritten.
    ADD COLUMN criteria_accepted boolean NOT NULL DEFAULT false;

CREATE INDEX factory_runs_shaping_run_idx ON factory_runs (shaping_run_id)
    WHERE shaping_run_id IS NOT NULL;
