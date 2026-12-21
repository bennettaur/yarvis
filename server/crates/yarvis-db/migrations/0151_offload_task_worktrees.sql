-- A harness task works in a worktree of the calling workspace's repo, on a
-- branch of its own, and reports what it committed there.

-- The repo folder and branch the task works in, and the remote branch a new
-- branch starts from (null for the workspace's base branch).
ALTER TABLE offload_tasks ADD COLUMN repo text;
ALTER TABLE offload_tasks ADD COLUMN branch text;
ALTER TABLE offload_tasks ADD COLUMN base text;
-- Where a harness task worked and what it committed: the worktree, branch,
-- commits and whether the remote has them.
ALTER TABLE offload_tasks ADD COLUMN work jsonb;
-- The harness's process group while it is alive, and when it started, so what
-- a crashed server left running can be told from a reused pid and killed.
ALTER TABLE offload_tasks ADD COLUMN harness_pid integer;
ALTER TABLE offload_tasks ADD COLUMN harness_pid_started_at text;
