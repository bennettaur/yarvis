-- PR review and the ship hand-off. After the build, a read-only Claude Code
-- run reviews the draft PR against the approved criteria. Findings go back
-- to the builder for a fix, up to the line's `fixRounds`. Once review
-- passes, the factory hands the PR to a ship stream and follows it until
-- the PR merges or closes.
--
-- A building run's stage gains `pr_review`. A fix round goes back to
-- `build`, with the PR already linked. A run whose review passed is
-- `pr_open` (shipping), with no stage, and no longer counts toward a line's
-- in-flight limit. It ends `merged` or `closed` with its PR, `handed_off`
-- when the user takes the PR over, or `failed` or `cancelled`.

-- Runs left `pr_open` by earlier builds had no review and no stream. They
-- end here, so the ship tick doesn't take them up.
UPDATE factory_runs
SET status = 'handed_off', finished_at = COALESCE(finished_at, now()), updated_at = now()
WHERE status = 'pr_open';

-- A shipping run is still live: its ticket can't be queued again until it
-- ends, or a second builder would start on it.
DROP INDEX factory_runs_live_source_idx;
CREATE UNIQUE INDEX factory_runs_live_source_idx
    ON factory_runs (repo_id, source_kind, source_number)
    WHERE status IN ('queued', 'building', 'pr_open');

-- One row per attempt at reviewing a run's PR, like factory_criteria_reviews.
-- `round` counts the reviews that answered since the user last asked for
-- another round of fixes, so a retried attempt keeps its round.
CREATE TABLE factory_pr_reviews (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES factory_runs(id) ON DELETE CASCADE,
    step_id uuid NOT NULL REFERENCES factory_steps(id) ON DELETE CASCADE,
    round integer NOT NULL,
    pr_number integer NOT NULL,
    -- The PR's head commit as GitHub reported it, which the review read.
    -- Null until the attempt has read it.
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
    -- The reviewer's words.
    needs_human_reason text,
    -- The app's own reason a person must look, from the files the change
    -- touches or a diff too big to show whole. Null when there is none.
    app_flag text,
    -- Whether the diff the reviewer got was cut short.
    diff_truncated boolean,
    -- The branch the PR targeted when it was reviewed, as GitHub reported it.
    base_ref text,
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

-- The ship stream carrying the run's PR once review passed.
ALTER TABLE factory_runs ADD COLUMN work_stream_id uuid
    REFERENCES work_streams(id) ON DELETE SET NULL;
-- Whether the factory opened that stream, rather than taking over one
-- already shipping the PR. Only a stream it opened is dropped when the run
-- ends early.
ALTER TABLE factory_runs ADD COLUMN work_stream_owned boolean NOT NULL DEFAULT false;
-- The ship stream's stage when the factory last saw it change, and when, so
-- a stream stuck in one stage can be raised with the user.
ALTER TABLE factory_runs ADD COLUMN ship_stage text;
ALTER TABLE factory_runs ADD COLUMN ship_stage_changed_at timestamp with time zone;
-- GitHub's node ID for the run's PR, read when the PR is reviewed. Heads-down
-- matches it in a call's arguments, since GraphQL names a PR by it.
ALTER TABLE factory_runs ADD COLUMN pr_node_id text;
-- The PR head a shipping run ships: what its last review read, or what the
-- user chose to ship after the PR changed. A head that moves past it asks.
ALTER TABLE factory_runs ADD COLUMN shipped_head_sha text;
-- When the tick last read a shipping run's PR from GitHub, so it reads at
-- most every few minutes.
ALTER TABLE factory_runs ADD COLUMN pr_checked_at timestamp with time zone;
-- The base branch the run ships against: what its last review saw. A PR
-- retargeted past it asks, like a head that moved.
ALTER TABLE factory_runs ADD COLUMN shipped_base_ref text;
-- The head and base GitHub reported when a "changed after review" request
-- was filed, so shipping it as is ships exactly what the user was shown.
ALTER TABLE factory_requests ADD COLUMN pr_head_sha text;
ALTER TABLE factory_requests ADD COLUMN pr_base_ref text;

CREATE INDEX factory_runs_work_stream_id ON factory_runs (work_stream_id);

-- A link the factory made, as opposed to one a chat turn or a heads-down
-- pass made. Heads-down doesn't take it as the user's go-ahead.
ALTER TYPE work_stream_link_source ADD VALUE 'factory';
