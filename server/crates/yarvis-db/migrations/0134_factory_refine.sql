-- Refine: before a run builds, a planner session reads the ticket and the
-- repo and writes the run's acceptance criteria. Run gate A then approves
-- them, or the line lets the build start on its own.

-- Where a run in flight (`building`) is. `status` stays the run's lifecycle,
-- so everything that counts or ends in-flight runs keeps working:
--   refine          the planner is writing criteria
--   criteria_review the criteria checker is reviewing them
--   gate_a          the criteria wait for the user's approval
--   build_queued    approved; the next tick starts the build
--   build           the builder works in its own workspace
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

-- The criteria checker: after refine, a read-only Claude Code run judges the
-- planner's criteria against the ticket and the repo. One row per attempt;
-- `round` counts the reviews that answered, so a retried attempt keeps its
-- round. The run's stage is `criteria_review` while one is in flight.
CREATE TABLE factory_criteria_reviews (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES factory_runs(id) ON DELETE CASCADE,
    step_id uuid NOT NULL REFERENCES factory_steps(id) ON DELETE CASCADE,
    round integer NOT NULL,
    -- Null until the agent run is registered.
    agent_run_id uuid REFERENCES agent_runs(id) ON DELETE SET NULL,
    -- `pass` or `revise`; null while the review runs and when it failed.
    verdict text,
    -- What the checker found, the checker's words: a JSON array of
    -- {kind, criterion, detail}.
    problems jsonb,
    -- The criteria it reviewed, as they were when it started.
    criteria jsonb NOT NULL,
    -- Whether the planner's checkout had uncommitted changes when the review
    -- started. Null when it couldn't be told. Recorded only; nothing waits on it.
    checkout_dirty boolean,
    -- Why the attempt failed: the run crashed, timed out or answered badly.
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone
);

CREATE INDEX factory_criteria_reviews_run_id ON factory_criteria_reviews (run_id);

CREATE TRIGGER factory_criteria_reviews_notify_change
AFTER INSERT OR UPDATE OR DELETE ON factory_criteria_reviews
FOR EACH ROW EXECUTE FUNCTION notify_change();

CREATE INDEX factory_criteria_reviews_step_id ON factory_criteria_reviews (step_id);

-- The checker's safety flag: a criterion touches CI, secrets, auth, new
-- dependencies or endpoints, weakens tests, or reaches outside the repo, so
-- a person approves at gate A whatever the line says. Its words.
ALTER TABLE factory_criteria_reviews ADD COLUMN needs_human boolean;
ALTER TABLE factory_criteria_reviews ADD COLUMN needs_human_reason text;
-- One entry per criterion, the checker's words: a JSON array of
-- {n, ok, evidence}.
ALTER TABLE factory_criteria_reviews ADD COLUMN evidence jsonb;

-- Who let the criteria through gate A: `user`, `auto` (the line), or
-- `auto_after_checker` (the line, after the checker passed them). The
-- builder's brief says which, so it knows how far to trust them.
ALTER TABLE factory_runs ADD COLUMN gate_a_passed_by text;

-- Planning workspaces the factory tried to archive after their run ended,
-- so one that keeps failing backs off and then stops being retried.
ALTER TABLE factory_runs ADD COLUMN planning_archive_attempts integer DEFAULT 0 NOT NULL;
ALTER TABLE factory_runs ADD COLUMN planning_archive_after timestamp with time zone;

-- What a request is for. Set by the app, never by a session, so answering
-- dispatches on it rather than on an option's label:
--   question       a session's question
--   blocked        a session's blocked report
--   unreported     the app's escalation after turns ended without a report
--   gate           run gate A
--   vague_refine   the escalation for a ticket too vague to refine
--   review_failed  the escalation after the criteria checker failed twice
ALTER TABLE factory_requests ADD COLUMN purpose text;
UPDATE factory_requests SET purpose = CASE
    WHEN kind = 'question' THEN 'question'
    WHEN body_source = 'app' THEN 'unreported'
    ELSE 'blocked'
END;
ALTER TABLE factory_requests ALTER COLUMN purpose SET NOT NULL;
-- On a gate the checker opened: the checker's words, shown labelled as its
-- own beside the planner's criteria.
ALTER TABLE factory_requests ADD COLUMN checker_notes text;

-- Claude Code tools a workspace's sessions start without, written into its
-- `.claude/settings.json` as `permissions.deny`. The factory's planning
-- workspaces deny the shell, the edit tools and the web tools.
ALTER TABLE workspaces ADD COLUMN denied_tools text[] DEFAULT '{}' NOT NULL;
