-- A run can hold several tickets, one per repo of an accepted plan. They
-- share its plan and gate A, then each is built, reviewed and shipped on its
-- own.
ALTER TABLE factory_tickets
    -- The ticket's place in its run, from 0. Builds, containers and refs of
    -- the first ticket are named by the run's id, and the others' by their own.
    ADD COLUMN position integer DEFAULT 0 NOT NULL,
    -- The acceptance criteria this ticket's PR has to meet.
    ADD COLUMN criteria jsonb,
    -- What GitHub said about the repo's visibility when the ticket was
    -- queued. Null when it couldn't be told, which counts as public.
    ADD COLUMN repo_private boolean,
    -- Why the ticket failed.
    ADD COLUMN error text,
    -- How far the ticket's builder has read the user's notes. The run's own
    -- `notes_read_through` is the planner's.
    ADD COLUMN notes_read_through timestamp with time zone,
    -- When the user queued this repo's part again. The ticket that took its
    -- place is another row, and this one no longer counts toward the run.
    ADD COLUMN replaced_at timestamp with time zone;

UPDATE factory_tickets t
SET criteria = f.criteria,
    repo_private = f.repo_private,
    error = CASE WHEN t.status = 'failed' THEN f.error END,
    notes_read_through = f.notes_read_through
FROM factory_runs f WHERE f.id = t.run_id;

-- A pause now holds a run's shipping PRs, and one left on a run that had
-- already gone on to ship was never meant to.
UPDATE factory_runs SET paused_at = NULL
WHERE paused_at IS NOT NULL AND status NOT IN ('queued', 'building');

ALTER TABLE factory_runs DROP COLUMN criteria, DROP COLUMN repo_private;

DROP INDEX factory_tickets_run_idx;
CREATE UNIQUE INDEX factory_tickets_run_position_idx ON factory_tickets (run_id, position);
CREATE UNIQUE INDEX factory_tickets_run_repo_idx ON factory_tickets (run_id, repo_id)
    WHERE replaced_at IS NULL;
