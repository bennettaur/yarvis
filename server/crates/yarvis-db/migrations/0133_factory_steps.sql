-- A factory run is made of steps, each one agent session doing one job, and
-- requests, anything waiting on the user.
--
-- A step's session reports its result through the factory's MCP tools. While
-- a step is `running`, its `session_key` binds that terminal to it: the tools
-- are offered only to the terminal a running step names, and finishing the
-- step ends the binding. A `waiting` step is held for the user and bound to
-- nothing.
CREATE TABLE factory_steps (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES factory_runs(id) ON DELETE CASCADE,
    -- Only `build` so far.
    kind text NOT NULL,
    -- `running`, `waiting`, `done`, `failed` or `cancelled`.
    status text DEFAULT 'running'::text NOT NULL,
    -- What the session reported: `done`, `waiting_for_human`, `blocked` or
    -- `failed`. Null until it reports, and on steps code settled.
    outcome text,
    summary text,
    data jsonb,
    workspace_id uuid REFERENCES workspaces(id) ON DELETE SET NULL,
    session_key text,
    -- Turns the session ended without reporting since it last reported or
    -- was answered. The engine reminds it once, then asks the user.
    unreported_turns integer DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    -- When the step last started running, so the build time limit doesn't
    -- count time spent waiting on the user.
    running_since timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

-- One live step per run.
CREATE UNIQUE INDEX factory_steps_live_run_idx
    ON factory_steps (run_id) WHERE status IN ('running', 'waiting');

-- The binding: a terminal answers for at most one running step.
CREATE UNIQUE INDEX factory_steps_bound_session_idx
    ON factory_steps (session_key) WHERE status = 'running';

CREATE TRIGGER factory_steps_notify_change
AFTER INSERT OR UPDATE OR DELETE ON factory_steps
FOR EACH ROW EXECUTE FUNCTION notify_change();

-- Every run already building or finished gets the build step it had. A run
-- still waiting for its workspace is left out: recording the workspace starts
-- its step.
INSERT INTO factory_steps
    (run_id, kind, status, workspace_id, session_key, created_at, started_at,
     running_since, finished_at, updated_at)
SELECT id, 'build',
       CASE status
           WHEN 'building' THEN 'running'
           WHEN 'pr_open' THEN 'done'
           ELSE status
       END,
       workspace_id,
       CASE WHEN status = 'building' AND workspace_id IS NOT NULL
            THEN 'ws-claude:' || workspace_id::text END,
       COALESCE(started_at, created_at), COALESCE(started_at, created_at),
       COALESCE(started_at, created_at), finished_at, updated_at
FROM factory_runs
WHERE status IN ('building', 'pr_open', 'failed', 'cancelled')
  AND (status <> 'cancelled' OR started_at IS NOT NULL)
  AND (status <> 'building' OR workspace_id IS NOT NULL);

-- `title` is always written by the app. `body` is what the session wrote and
-- is shown as its words, never as the app's.
CREATE TABLE factory_requests (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES factory_runs(id) ON DELETE CASCADE,
    -- The step it holds up. Null for a request about the whole run.
    step_id uuid REFERENCES factory_steps(id) ON DELETE CASCADE,
    -- `question` or `escalation`.
    kind text NOT NULL,
    -- `open`, `answered` or `cancelled`.
    status text DEFAULT 'open'::text NOT NULL,
    title text NOT NULL,
    body text,
    -- Up to three `{ label, recommended }` choices.
    options jsonb DEFAULT '[]'::jsonb NOT NULL,
    answer text,
    -- The option the user picked, when they picked one.
    choice text,
    answered_by text,
    answered_via text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    answered_at timestamp with time zone
);

-- One open request per step, so a session can't flood the bell.
CREATE UNIQUE INDEX factory_requests_open_step_idx
    ON factory_requests (step_id) WHERE status = 'open';

CREATE INDEX factory_requests_status_idx ON factory_requests (status, created_at);

CREATE TRIGGER factory_requests_notify_change
AFTER INSERT OR UPDATE OR DELETE ON factory_requests
FOR EACH ROW EXECUTE FUNCTION notify_change();
