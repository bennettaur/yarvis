-- Changes a verification report suggests. The report keeps the model run that
-- wrote them, and why it failed when it did.
ALTER TABLE verification_reports
    -- When a run was last asked for, so that two requests don't start two.
    ADD COLUMN suggestion_claimed_at timestamptz,
    ADD COLUMN suggestion_run_id uuid,
    ADD COLUMN suggestion_error text,
    -- How many of the run's suggestions weren't saved, by why.
    ADD COLUMN suggestions_left_out jsonb,
    -- When the run's answer was saved; NULL until then.
    ADD COLUMN suggested_at timestamptz;

ALTER TABLE improvement_suggestions
    ADD COLUMN report_id uuid REFERENCES verification_reports(id) ON DELETE CASCADE,
    -- What supports it, counted and written by Yarvis.
    ADD COLUMN evidence text,
    -- Rows of one report share their created_at.
    ADD COLUMN position bigint GENERATED ALWAYS AS IDENTITY,
    -- The workspace the user sent it to.
    ADD COLUMN workspace_id uuid REFERENCES workspaces(id) ON DELETE SET NULL,
    DROP CONSTRAINT improvement_suggestions_suggested_by_check,
    ADD CONSTRAINT improvement_suggestions_suggested_by_check
        CHECK (suggested_by IN ('chat', 'heads-down', 'report')),
    ADD CHECK ((suggested_by = 'report') = (report_id IS NOT NULL));

CREATE INDEX improvement_suggestions_report ON improvement_suggestions (report_id);
