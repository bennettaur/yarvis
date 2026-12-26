-- A check, hook or test that would stop a review report's finding from
-- recurring, suggested because the user agreed with the same kind of problem
-- on other PRs of the repo.
CREATE TABLE prevention_suggestions (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    -- The PR's ref key without its number, lowercased.
    repo_key text NOT NULL,
    ref_key text NOT NULL,
    head_sha text NOT NULL,
    run_id uuid REFERENCES agent_runs (id) ON DELETE SET NULL,
    kind text NOT NULL,
    change text NOT NULL,
    -- The findings it would have caught, most severe first.
    findings jsonb NOT NULL,
    -- The command it joins, and the line that defines it.
    joined_check jsonb NOT NULL,
    past_cases jsonb NOT NULL,
    false_alarms jsonb NOT NULL,
    -- Whether a finding or past case behind it may describe a hole, so starting
    -- the work can check again that the repo is private.
    security_evidence boolean NOT NULL,
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'dismissed')),
    created_at timestamptz NOT NULL DEFAULT now(),
    decided_at timestamptz
);

CREATE INDEX prevention_suggestions_repo_idx ON prevention_suggestions (repo_key);
