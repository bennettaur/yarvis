-- Refine: before a run builds, a planner session reads the ticket and the
-- repo and writes the run's acceptance criteria. Run gate A then approves
-- them, or the line lets the build start on its own.

-- Where a run in flight (`building`) is. `status` stays the run's lifecycle,
-- so everything that counts or ends in-flight runs keeps working:
--   refine       the planner is writing criteria
--   gate_a       the criteria wait for the user's approval
--   build_queued approved; the next tick starts the build
--   build        the builder works in its own workspace
-- Null outside `building`.
ALTER TABLE factory_runs ADD COLUMN stage text;
-- When `stage` last changed, so a stage that never got its workspace (a
-- server that died in between) times out from when it began.
ALTER TABLE factory_runs ADD COLUMN stage_changed_at timestamp with time zone;
-- The workspace the planner reads the repo in. It makes no PRs.
ALTER TABLE factory_runs ADD COLUMN planning_workspace_id uuid
    REFERENCES workspaces(id) ON DELETE SET NULL;
-- The acceptance criteria, a JSON array of strings, written by the planner.
ALTER TABLE factory_runs ADD COLUMN criteria jsonb;
-- How complete refine judged the ticket: complete, gaps, vague or too_big.
ALTER TABLE factory_runs ADD COLUMN refine_verdict text;
-- The planner's notes on the ticket, shown beside the criteria.
ALTER TABLE factory_runs ADD COLUMN refine_notes text;
-- Refine said the ticket is too big for one PR. Shown on the run; the run
-- still builds as one PR until breakdown exists.
ALTER TABLE factory_runs ADD COLUMN too_big boolean DEFAULT false NOT NULL;

-- Runs already building were built without refine.
UPDATE factory_runs SET stage = 'build', stage_changed_at = COALESCE(started_at, now())
WHERE status = 'building';

-- A run gate: the user approves the run's plan before it goes on.
ALTER TYPE factory_request_kind ADD VALUE 'gate';
