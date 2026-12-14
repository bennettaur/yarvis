-- PR review and the ship hand-off. After the build, a read-only Claude Code
-- run reviews the draft PR against the approved criteria. Findings go back
-- to the builder for a fix, up to the line's `fixRounds`. Once review
-- passes, the factory opens a ship stream for the PR and follows it until
-- the PR merges or closes.
--
-- A building run's stage gains `pr_review`. A fix round goes back to
-- `build`, with the PR already linked. A run whose review passed is
-- `pr_open`, with no stage, and no longer counts toward a line's in-flight
-- limit. It ends `merged` or `closed` with its PR, or `failed` or
-- `cancelled` from an escalation.

-- One row per attempt at reviewing a run's PR, like factory_criteria_reviews.
-- `round` counts the reviews that answered since the user last restarted
-- the fixes, so a retried attempt keeps its round.
CREATE TABLE factory_pr_reviews (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES factory_runs(id) ON DELETE CASCADE,
    step_id uuid NOT NULL REFERENCES factory_steps(id) ON DELETE CASCADE,
    round integer NOT NULL,
    pr_number integer NOT NULL,
    -- The PR's head commit as the forge reported it when the review started.
    head_sha text,
    -- Null until the agent run is registered.
    agent_run_id uuid REFERENCES agent_runs(id) ON DELETE SET NULL,
    -- `pass` or `fix`; null while the review runs and when it failed.
    verdict text,
    -- The reviewer's words: a JSON array of {criterion, kind, location, detail}.
    findings jsonb,
    -- The reviewer's words: one {n, met, evidence} per criterion.
    criteria_results jsonb,
    -- The criteria it reviewed against, as they were when it started.
    criteria jsonb NOT NULL,
    needs_human boolean,
    needs_human_reason text,
    -- Whether the build workspace's checkout was off the PR's head (another
    -- commit, or uncommitted changes) when the review started. Null when it
    -- couldn't be told.
    checkout_off_head boolean,
    -- Why the attempt failed: the run crashed, timed out or answered badly.
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone
);

CREATE INDEX factory_pr_reviews_run_id ON factory_pr_reviews (run_id);
CREATE INDEX factory_pr_reviews_step_id ON factory_pr_reviews (step_id);

CREATE TRIGGER factory_pr_reviews_notify_change
AFTER INSERT OR UPDATE OR DELETE ON factory_pr_reviews
FOR EACH ROW EXECUTE FUNCTION notify_change();

-- The ship stream the factory opened for the run's PR once review passed.
ALTER TABLE factory_runs ADD COLUMN work_stream_id uuid
    REFERENCES work_streams(id) ON DELETE SET NULL;
-- The ship stream's stage when the factory last saw it change, and when, so
-- a stream stuck in one stage can be raised with the user.
ALTER TABLE factory_runs ADD COLUMN ship_stage text;
ALTER TABLE factory_runs ADD COLUMN ship_stage_changed_at timestamp with time zone;

-- A link the factory made, as opposed to one a chat turn or a heads-down
-- pass made. Heads-down doesn't take it as the user's go-ahead.
ALTER TYPE work_stream_link_source ADD VALUE 'factory';
