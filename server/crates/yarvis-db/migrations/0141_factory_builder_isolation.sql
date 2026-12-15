-- Builder isolation: how a factory builder is kept away from the user's
-- credentials. `host` is today's builder; `locked` (Claude Code's sandbox,
-- locked down) and `container` (a Linux VM) come later.

-- The least isolation any run on this repo may build with, whatever its line
-- says. Null means no floor.
ALTER TABLE repos ADD COLUMN min_builder_isolation text
    CHECK (min_builder_isolation IN ('host', 'locked', 'container'));
-- Whether the repo can build and test on Linux. `container` is refused for a
-- repo without it.
ALTER TABLE repos ADD COLUMN container_builds boolean DEFAULT false NOT NULL;

-- The mode the run's build started with: the stricter of its line snapshot's
-- and the repo floor. Null on runs that never built, and on runs from before
-- this existed, which built on the host. Fix rounds and resumes read it and
-- never resolve the mode again.
ALTER TABLE factory_runs ADD COLUMN builder_isolation text
    CHECK (builder_isolation IN ('host', 'locked', 'container'));

-- What each ended run cost and how it went, so builder isolation modes can
-- be compared. Written once per run by the engine after the run ends. A
-- transcript count is null, never zero, when no Claude Code transcript was
-- read: a harness that writes none, one since deleted, a run that ended over
-- a week before it was recorded, or a read cut off by the size or time limit.
CREATE TABLE factory_run_metrics (
    run_id uuid NOT NULL PRIMARY KEY REFERENCES factory_runs(id) ON DELETE CASCADE,
    -- Copied from the run, so the comparison groups without a join. Null
    -- for a run that never started a build.
    builder_isolation text,
    -- The run's final status (`merged`, `failed`, `cancelled`,
    -- `handed_off`), and its error when it has one.
    outcome text NOT NULL,
    outcome_reason text,
    -- Times the PR reviewer sent the PR back to the builder.
    reviewer_fix_rounds integer NOT NULL,
    -- Times the user sent an app run's PR back after its CI failed. Null on
    -- a `user` run, whose CI the ship stream follows outside the factory.
    ci_fix_rounds integer,
    -- Wall time of the build steps, summed.
    build_seconds integer,
    -- From the build's start to the builder's first `git commit` that didn't
    -- fail, read from the transcript.
    first_commit_seconds integer,
    -- From the build's start to the merge. Null unless it merged.
    merge_seconds integer,
    -- Summed over the build workspace's Claude Code sessions and their
    -- subagents.
    input_tokens bigint,
    output_tokens bigint,
    cache_read_tokens bigint,
    cache_write_tokens bigint,
    -- How many transcript files were read for the counts above.
    transcripts integer NOT NULL,
    -- Tool results the macOS sandbox refused ("Operation not permitted").
    sandbox_denials integer,
    -- Tool results where a shell said "command not found".
    missing_tool_commands integer,
    -- Requests the builder itself raised (questions and blocks).
    bell_items integer NOT NULL,
    recorded_at timestamp with time zone DEFAULT now() NOT NULL
);
