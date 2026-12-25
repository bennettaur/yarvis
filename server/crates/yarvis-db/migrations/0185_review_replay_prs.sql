-- The past PRs verification is run again on, to compare a change to the checks before and after. Each
-- is one PR at one head. The results are agent_runs rows of the kind verification-replay.
CREATE TABLE review_replay_prs (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    ref_key text NOT NULL,
    ref jsonb NOT NULL,
    head_sha text NOT NULL,
    merge_base_sha text NOT NULL,
    -- False when no run or PR row had the merge base for this head, so git worked it out.
    base_recorded boolean NOT NULL,
    -- What the checks are told about the PR, kept so that every replay reads the same text.
    detail jsonb NOT NULL,
    tickets jsonb NOT NULL,
    added_at timestamp with time zone DEFAULT now() NOT NULL,
    UNIQUE (ref_key, head_sha)
);
