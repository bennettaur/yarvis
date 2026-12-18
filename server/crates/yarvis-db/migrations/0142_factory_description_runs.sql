-- Description runs: a ticket written in Yarvis rather than filed in a
-- tracker, so it has no issue number or URL. source_key, when set, names
-- where the description came from, so one source can't have two live runs.
-- Numbered 0142 to stay clear of 0141 on the builder-isolation branch.
ALTER TABLE factory_runs
    ALTER COLUMN source_number DROP NOT NULL,
    ALTER COLUMN source_url DROP NOT NULL,
    ADD COLUMN source_key text,
    ADD CONSTRAINT factory_runs_source_shape CHECK (
        (source_kind = 'github_issue'
            AND source_number IS NOT NULL AND source_url IS NOT NULL AND source_key IS NULL)
        OR (source_kind = 'description'
            AND source_number IS NULL AND source_url IS NULL)
    );

CREATE UNIQUE INDEX factory_runs_live_source_key_idx
    ON factory_runs (repo_id, source_key)
    WHERE source_kind = 'description' AND source_key IS NOT NULL
      AND status IN ('queued', 'building', 'pr_open');
