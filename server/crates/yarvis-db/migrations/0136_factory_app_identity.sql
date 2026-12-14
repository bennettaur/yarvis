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
