-- A harness task works in a worktree of the calling workspace's repo, on a
-- branch of its own, and reports what it committed there.

-- The repo folder, branch and base the session asked for. Null means the only
-- repo, a fresh branch, and the workspace's base branch.
ALTER TABLE offload_tasks ADD COLUMN repo text;
ALTER TABLE offload_tasks ADD COLUMN branch text;
ALTER TABLE offload_tasks ADD COLUMN base text;
-- Where a harness task worked and what it committed: the worktree, branch,
-- commits and whether the remote has them.
ALTER TABLE offload_tasks ADD COLUMN work jsonb;

-- Two tasks on one branch would edit the same worktree at once.
CREATE INDEX offload_tasks_branch ON offload_tasks (workspace_id, repo, branch)
    WHERE status IN ('queued', 'running') AND branch IS NOT NULL;
