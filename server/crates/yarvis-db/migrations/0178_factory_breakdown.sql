-- Breakdown: after gate A the planner can split a run's work into tickets,
-- one pull request each, which the user approves at gate B.
ALTER TABLE factory_runs
    -- The split the planner last proposed, with the approved criteria it
    -- covers. The tickets are made from it once it passes gate B.
    ADD COLUMN breakdown jsonb,
    -- `user`, `auto` or `auto_after_checker`. Null until then.
    ADD COLUMN gate_b_passed_by text;

ALTER TABLE factory_tickets
    -- The ticket's number in the breakdown, from 1, which a ticket built again
    -- keeps. Null when the run was never broken down.
    ADD COLUMN number integer,
    -- The planner's words.
    ADD COLUMN title text,
    ADD COLUMN scope text,
    -- Numbers of the run's tickets that have to merge first.
    ADD COLUMN depends_on integer[] DEFAULT '{}' NOT NULL,
    -- Files and folders the planner expects the ticket to change.
    ADD COLUMN expected_paths text[] DEFAULT '{}' NOT NULL;

DROP INDEX factory_tickets_run_repo_idx;
CREATE UNIQUE INDEX factory_tickets_run_repo_idx ON factory_tickets (run_id, repo_id)
    WHERE replaced_at IS NULL AND number IS NULL;
CREATE UNIQUE INDEX factory_tickets_run_number_idx ON factory_tickets (run_id, number)
    WHERE replaced_at IS NULL AND number IS NOT NULL;

-- The checker reviews the breakdown the way it reviews the criteria. For one of
-- those, `criteria` holds the tickets' titles.
ALTER TABLE factory_criteria_reviews
    ADD COLUMN subject text DEFAULT 'criteria' NOT NULL
        CHECK (subject IN ('criteria', 'breakdown'));
