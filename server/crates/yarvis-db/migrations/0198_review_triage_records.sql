-- What the decision model answered about a verification report's tripwires,
-- beside what the malicious-intent check decided.
ALTER TABLE decision_records DROP CONSTRAINT decision_records_decision_check;
ALTER TABLE decision_records ADD CONSTRAINT decision_records_decision_check
    CHECK (decision IN ('attention-triage', 'memory-save', 'memory-replace', 'report-tripwire'));

ALTER TABLE decision_records
    -- The check's run. Deleting it deletes the record.
    ADD COLUMN agent_run_id uuid REFERENCES agent_runs (id) ON DELETE CASCADE,
    -- The tripwire's place and rule.
    ADD COLUMN subject text,
    -- The file it is in, which the eval matches the check's findings on.
    ADD COLUMN path text,
    -- The pull request, and the commit the check read.
    ADD COLUMN ref_key text,
    ADD COLUMN head_sha text,
    -- What the check decided. NULL when it has nothing to compare.
    ADD COLUMN outcome text,
    -- The text the model was given, PR code included, so the eval can ask the
    -- same thing again. No route returns it.
    ADD COLUMN input text;

CREATE INDEX decision_records_agent_run_idx
    ON decision_records (agent_run_id) WHERE agent_run_id IS NOT NULL;
