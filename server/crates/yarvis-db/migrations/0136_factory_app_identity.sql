-- The GitHub App identity: on a repo set to `app`, factory builders hold no
-- write credential. The engine publishes each finished build as one commit
-- GitHub signs as the yarvis bot (`createCommitOnBranch`), opens the PR as
-- the bot, and merges it through the app once the user approves it in Yarvis.

-- How factory sessions reach GitHub on this repo: `user` (the user's own `gh`
-- login, as every workspace session) or `app` (the yarvis GitHub App).
ALTER TABLE repos ADD COLUMN github_identity text DEFAULT 'user'::text NOT NULL
    CHECK (github_identity IN ('user', 'app'));

-- The identity the run's build started with, so editing the repo mid-run
-- doesn't change who pushes for it. Null on runs that never built, and on
-- runs from before this existed, which count as `user`.
ALTER TABLE factory_runs ADD COLUMN github_identity text;
-- The branch the engine publishes the run's commits to, on GitHub.
ALTER TABLE factory_runs ADD COLUMN pr_branch text;
-- The last commit the engine published on that branch. A build's next
-- change must descend from it, and only this head can be approved and merged.
ALTER TABLE factory_runs ADD COLUMN published_head_sha text;
-- The GitHub review the engine submitted for the user when they tapped
-- Approve in Yarvis, and the commit it approved. Only that review counts
-- toward a merge; an approval from anywhere else doesn't.
ALTER TABLE factory_runs ADD COLUMN approval_review_id bigint;
ALTER TABLE factory_runs ADD COLUMN approval_sha text;
-- When that approval was recorded, so a PR whose CI never starts is
-- reported once it has waited long enough.
ALTER TABLE factory_runs ADD COLUMN approved_at timestamp with time zone;
-- Held by whichever server is publishing the run's build or moving its PR
-- on, so two never do it at once. It holds no transaction open across
-- GitHub calls, and lapses so a crashed holder doesn't block the run.
ALTER TABLE factory_runs ADD COLUMN app_claimed_until timestamp with time zone;

-- One open request per run among those filed with no step, such as the
-- approval request.
CREATE UNIQUE INDEX factory_requests_open_run_idx
    ON factory_requests (run_id) WHERE status = 'open' AND step_id IS NULL;
