-- Tasks a Claude Code session hands to Yarvis through the MCP endpoint's
-- offload tools, so the work doesn't use up the session's context. They run
-- one queue for the whole database, at most `offload.maxConcurrent` at once,
-- because the model behind them is often a local one that serves only a few
-- requests at a time.

CREATE TYPE offload_task_status AS ENUM ('queued', 'running', 'succeeded', 'failed', 'cancelled');

CREATE TABLE offload_tasks (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    -- The workspace whose session queued it. Status and cancel calls only
    -- reach tasks of the caller's own workspace, or of no workspace when the
    -- caller names none.
    workspace_id uuid REFERENCES workspaces(id) ON DELETE CASCADE,
    -- Who does the work: `yarvis` for the Yarvis agent.
    assistant text NOT NULL,
    task text NOT NULL,
    -- Material the session passed along, fenced as data when the task runs.
    context text,
    status offload_task_status DEFAULT 'queued' NOT NULL,
    -- The assistant's answer. Model-written, so it goes back fenced.
    result text,
    error text,
    -- The instance running it, and when it last showed it was still alive.
    -- A running task whose heartbeat is stale belonged to a server that died.
    runner text,
    heartbeat_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    started_at timestamp with time zone,
    finished_at timestamp with time zone
);

CREATE INDEX offload_tasks_queued ON offload_tasks (created_at) WHERE status = 'queued';
-- For the cascade when a workspace is deleted.
CREATE INDEX offload_tasks_workspace ON offload_tasks (workspace_id);

-- The stale sweep and the running counts, without scanning finished history.
CREATE INDEX offload_tasks_running ON offload_tasks (heartbeat_at) WHERE status = 'running';
