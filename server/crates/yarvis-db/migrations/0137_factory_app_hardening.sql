-- Set when the factory creates a workspace to build on a repo that uses the
-- GitHub App, before any session can start in it. Every agent session
-- launched there gets the read-only `gh` and unsigned commits, whoever
-- starts it, including after a crash before the run row names the workspace.
ALTER TABLE workspaces ADD COLUMN factory_app_builder boolean DEFAULT false NOT NULL;

-- When the engine took the run's PR out of draft. Only a check that finished
-- after this counts toward the merge, so CI that ran on the draft, or that
-- was skipped, never lets the PR merge.
ALTER TABLE factory_runs ADD COLUMN pr_ready_at timestamp with time zone;
