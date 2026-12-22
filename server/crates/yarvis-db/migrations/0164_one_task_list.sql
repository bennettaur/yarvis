-- One task list. Each task has an owner, who is meant to do it, and a
-- reporter, who wrote it down. The assistant's own todos move in as tasks it
-- owns; `agent_todos` keeps its rows but nothing reads or writes it any more.

CREATE TYPE task_owner AS ENUM ('user', 'yarvis');
-- 'agent' is a coding agent on the MCP endpoint.
CREATE TYPE task_reporter AS ENUM ('user', 'yarvis', 'agent');
CREATE TYPE task_stage AS ENUM ('in_progress', 'blocked', 'wont_do');

ALTER TABLE tasks
  ADD COLUMN owner task_owner NOT NULL DEFAULT 'user',
  ADD COLUMN reporter task_reporter NOT NULL DEFAULT 'user',
  -- The agent's own name for itself, for display only.
  ADD COLUMN reporter_name text,
  -- Where an agent reported it from. Not `workspace_id`: archiving a workspace
  -- completes the tasks linked through that.
  ADD COLUMN reporter_workspace_id uuid REFERENCES workspaces(id) ON DELETE SET NULL,
  -- Detail on top of `status`, which alone says whether the task is still to do.
  ADD COLUMN stage task_stage,
  ADD COLUMN priority project_item_priority,
  ADD COLUMN due_at timestamp with time zone,
  ADD COLUMN progress jsonb NOT NULL DEFAULT '[]'::jsonb,
  ADD COLUMN updated_at timestamp with time zone NOT NULL DEFAULT now();

UPDATE tasks SET updated_at = coalesce(completed_at, created_at);
-- Only the chat assistant records the session a task came from.
UPDATE tasks SET reporter = 'yarvis' WHERE source_session_id IS NOT NULL;

-- The ids carry over, so events and dismissals that name a todo still match.
-- `scope` means nothing for a task Yarvis owns, but the column needs a value.
INSERT INTO tasks (
  id, title, status, stage, scope, notes, progress, priority, project_id, due_at,
  owner, reporter, created_at, updated_at, completed_at
)
SELECT
  id,
  title,
  (CASE WHEN status IN ('done', 'wont_do') THEN 'done' ELSE 'open' END)::task_status,
  (CASE WHEN status IN ('in_progress', 'blocked', 'wont_do') THEN status::text END)::task_stage,
  'weekly',
  details,
  notes,
  priority,
  project_id,
  due_at,
  'yarvis',
  'yarvis',
  created_at,
  updated_at,
  CASE WHEN status IN ('done', 'wont_do') THEN coalesce(closed_at, updated_at) END
FROM agent_todos;

ALTER TABLE tasks
  ADD CONSTRAINT tasks_stage_fits_status CHECK (
    stage IS NULL OR (stage = 'wont_do') = (status = 'done')
  ),
  -- An outside agent never writes the assistant's plan.
  ADD CONSTRAINT tasks_agents_report_to_the_user CHECK (
    reporter <> 'agent' OR owner = 'user'
  );

CREATE INDEX tasks_owner_status_idx ON tasks (owner, status);

COMMENT ON TABLE agent_todos IS 'Superseded by tasks with owner = ''yarvis''. Kept for its old rows.';
