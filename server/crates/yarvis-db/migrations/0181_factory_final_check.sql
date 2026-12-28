-- The final check: once every ticket of a run with several has merged, a
-- checker reads the merged code, and the user may sign the run off at gate C.
ALTER TABLE factory_criteria_reviews
    DROP CONSTRAINT factory_criteria_reviews_subject_check,
    ADD CONSTRAINT factory_criteria_reviews_subject_check
        CHECK (subject IN ('criteria', 'breakdown', 'integration'));

ALTER TABLE factory_runs
    -- When the engine closed the issue of a run whose PRs don't, since each
    -- one is only part of it.
    ADD COLUMN issue_closed_at timestamp with time zone;

-- The issues of runs that ended before this are the user's to close.
UPDATE factory_runs SET issue_closed_at = finished_at WHERE status = 'merged';
