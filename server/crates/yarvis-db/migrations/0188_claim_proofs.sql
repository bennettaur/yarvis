-- Runs of the tests behind a claim ledger's claims, on the PR's base and head. Each row is one run of
-- the tests one claims result named; its results show on that result's claims.
CREATE TABLE claim_proofs (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    workspace_id uuid NOT NULL REFERENCES review_workspaces(id) ON DELETE CASCADE,
    pr_id uuid NOT NULL REFERENCES review_workspace_prs(id) ON DELETE CASCADE,
    -- The agent_runs row whose claims these are.
    claims_run_id uuid NOT NULL,
    head_sha text NOT NULL,
    status text DEFAULT 'running'::text NOT NULL,
    instance text NOT NULL,
    -- The scratch copies it runs in, which are removed once it has ended.
    copy_ids uuid[] NOT NULL,
    results jsonb,
    error text,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone
);

CREATE INDEX claim_proofs_pr_idx ON claim_proofs USING btree (pr_id, started_at DESC);
