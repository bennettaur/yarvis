-- A factory build that runs in a container keeps its code there: the
-- workspace records the repo, branch and PRs but has no checkout on the host.
-- Set by the factory engine when it creates the workspace, and never changed.
ALTER TABLE workspaces ADD COLUMN code_in_container boolean DEFAULT false NOT NULL;

-- The server instance that runs a container build's bridge and session. Only
-- it restarts them, or recreates a container that went missing.
ALTER TABLE factory_runs ADD COLUMN builder_instance text;
