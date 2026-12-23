-- One pull request's worth of a run's work. A run is the ticket the user
-- queued: its source, its plan and gate A. Building it, reviewing its PR and
-- shipping that PR happen to a ticket.
CREATE TABLE factory_tickets (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES factory_runs(id) ON DELETE CASCADE,
    -- The repo the PR goes to. The run's own `repo_id` is where its source
    -- ticket lives and where the planner reads.
    repo_id uuid NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    -- `waiting` until the run's criteria pass gate A, then `build_queued`,
    -- `build`, `pr_review` and `pr_open`, and last `merged`, `closed`,
    -- `handed_off`, `failed` or `cancelled`.
    status text DEFAULT 'waiting'::text NOT NULL CHECK (status IN (
        'waiting', 'build_queued', 'build', 'pr_review', 'pr_open',
        'merged', 'closed', 'handed_off', 'failed', 'cancelled')),
    status_changed_at timestamp with time zone DEFAULT now() NOT NULL,
    -- The build's workspace.
    workspace_id uuid REFERENCES workspaces(id) ON DELETE SET NULL,
    -- `user` or `app`, and `host`, `locked` or `container`, as resolved when
    -- the build started. Null before then.
    github_identity text,
    builder_isolation text
        CHECK (builder_isolation IN ('host', 'locked', 'container')),
    -- For a container build: the instance that started it, when its container
    -- got its checkout and home folder, and when the user stopped its session.
    builder_instance text,
    container_seeded_at timestamp with time zone,
    container_session_stopped_at timestamp with time zone,
    pr_number integer,
    pr_url text,
    -- GitHub's GraphQL id for the PR.
    pr_node_id text,
    -- The branch the engine publishes to on the app identity, and the last
    -- commit it published there.
    pr_branch text,
    published_head_sha text,
    -- The PR head and base the ticket ships.
    shipped_head_sha text,
    shipped_base_ref text,
    -- When the tick last read the PR from GitHub.
    pr_checked_at timestamp with time zone,
    -- When the engine took the PR out of draft.
    pr_ready_at timestamp with time zone,
    -- The approval the engine submitted for the user, and what it approved.
    approval_review_id bigint,
    approval_sha text,
    approved_at timestamp with time zone,
    -- One server at a time publishes the build or moves its PR on.
    app_claimed_until timestamp with time zone,
    -- The ship stream carrying the PR, whether the factory opened it, and its
    -- stage as the factory last saw it.
    work_stream_id uuid REFERENCES work_streams(id) ON DELETE SET NULL,
    work_stream_owned boolean DEFAULT false NOT NULL,
    ship_stage text,
    ship_stage_changed_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

-- Each run has exactly one ticket, and queries join the two on that.
CREATE UNIQUE INDEX factory_tickets_run_idx ON factory_tickets (run_id);
CREATE INDEX factory_tickets_status_idx ON factory_tickets (status);
CREATE INDEX factory_tickets_workspace_idx ON factory_tickets (workspace_id);
CREATE INDEX factory_tickets_work_stream_idx ON factory_tickets (work_stream_id);

CREATE TRIGGER factory_tickets_notify_change
AFTER INSERT OR UPDATE OR DELETE ON factory_tickets
FOR EACH ROW EXECUTE FUNCTION notify_change();

INSERT INTO factory_tickets
    (run_id, repo_id, status, status_changed_at, workspace_id, github_identity,
     builder_isolation, builder_instance, container_seeded_at,
     container_session_stopped_at, pr_number, pr_url, pr_node_id, pr_branch,
     published_head_sha, shipped_head_sha, shipped_base_ref, pr_checked_at,
     pr_ready_at, approval_review_id, approval_sha, approved_at,
     app_claimed_until, work_stream_id, work_stream_owned, ship_stage,
     ship_stage_changed_at, created_at, updated_at)
SELECT id, repo_id,
       CASE
           WHEN status = 'queued' THEN 'waiting'
           WHEN status = 'building' AND stage IN ('build_queued', 'build', 'pr_review') THEN stage
           WHEN status = 'building' THEN 'waiting'
           ELSE status
       END,
       COALESCE(finished_at, stage_changed_at, started_at, created_at),
       workspace_id, github_identity,
       builder_isolation, builder_instance, container_seeded_at,
       container_session_stopped_at, pr_number, pr_url, pr_node_id, pr_branch,
       published_head_sha, shipped_head_sha, shipped_base_ref, pr_checked_at,
       pr_ready_at, approval_review_id, approval_sha, approved_at,
       app_claimed_until, work_stream_id, work_stream_owned, ship_stage,
       ship_stage_changed_at, created_at, updated_at
FROM factory_runs;

-- A run's `stage` covers its planning: `refine`, `criteria_review` and
-- `gate_a`. Past gate A the ticket's status says where the work is.
UPDATE factory_runs SET stage = NULL WHERE stage IN ('build_queued', 'build', 'pr_review');

ALTER TABLE factory_runs
    DROP COLUMN workspace_id,
    DROP COLUMN github_identity,
    DROP COLUMN builder_isolation,
    DROP COLUMN builder_instance,
    DROP COLUMN container_seeded_at,
    DROP COLUMN container_session_stopped_at,
    DROP COLUMN pr_number,
    DROP COLUMN pr_url,
    DROP COLUMN pr_node_id,
    DROP COLUMN pr_branch,
    DROP COLUMN published_head_sha,
    DROP COLUMN shipped_head_sha,
    DROP COLUMN shipped_base_ref,
    DROP COLUMN pr_checked_at,
    DROP COLUMN pr_ready_at,
    DROP COLUMN approval_review_id,
    DROP COLUMN approval_sha,
    DROP COLUMN approved_at,
    DROP COLUMN app_claimed_until,
    DROP COLUMN work_stream_id,
    DROP COLUMN work_stream_owned,
    DROP COLUMN ship_stage,
    DROP COLUMN ship_stage_changed_at;

-- Null for a step of the whole run: `refine` and `criteria_review`.
ALTER TABLE factory_steps ADD COLUMN ticket_id uuid
    REFERENCES factory_tickets(id) ON DELETE CASCADE;
UPDATE factory_steps s SET ticket_id = t.id
FROM factory_tickets t
WHERE t.run_id = s.run_id AND s.kind IN ('build', 'pr_review');
ALTER TABLE factory_steps ADD CONSTRAINT factory_steps_ticket_kind
    CHECK ((ticket_id IS NOT NULL) = (kind IN ('build', 'pr_review')));

-- One live step per ticket, and one for the run itself.
DROP INDEX factory_steps_live_run_idx;
CREATE UNIQUE INDEX factory_steps_live_run_idx
    ON factory_steps (run_id)
    WHERE status IN ('running', 'waiting') AND ticket_id IS NULL;
CREATE UNIQUE INDEX factory_steps_live_ticket_idx
    ON factory_steps (ticket_id) WHERE status IN ('running', 'waiting');

ALTER TABLE factory_pr_reviews ADD COLUMN ticket_id uuid
    REFERENCES factory_tickets(id) ON DELETE CASCADE;
UPDATE factory_pr_reviews v SET ticket_id = t.id
FROM factory_tickets t WHERE t.run_id = v.run_id;
ALTER TABLE factory_pr_reviews ALTER COLUMN ticket_id SET NOT NULL;
CREATE INDEX factory_pr_reviews_ticket_id ON factory_pr_reviews (ticket_id);

-- Null for a request about the whole run: its start, its plan or gate A.
ALTER TABLE factory_requests ADD COLUMN ticket_id uuid
    REFERENCES factory_tickets(id) ON DELETE CASCADE;
UPDATE factory_requests q SET ticket_id = s.ticket_id
FROM factory_steps s WHERE s.id = q.step_id;
-- Requests about a shipping PR are filed with no step.
UPDATE factory_requests q SET ticket_id = t.id
FROM factory_tickets t
WHERE t.run_id = q.run_id AND q.step_id IS NULL
  AND q.purpose IN ('ship_stalled', 'pr_closed', 'stream_dropped', 'pr_head_changed',
                    'approve_pr', 'app_pr_unpublished', 'app_checks_failed',
                    'app_head_moved', 'app_merge_refused', 'app_merge_blocked');
CREATE INDEX factory_requests_ticket_idx ON factory_requests (ticket_id);

-- One open request filed with no step per ticket, and one for the run itself.
DROP INDEX factory_requests_open_run_idx;
CREATE UNIQUE INDEX factory_requests_open_run_idx
    ON factory_requests (run_id)
    WHERE status = 'open' AND step_id IS NULL AND ticket_id IS NULL;
CREATE UNIQUE INDEX factory_requests_open_ticket_idx
    ON factory_requests (ticket_id) WHERE status = 'open' AND step_id IS NULL;

-- Set only on `pr_retired`, which is claimed once per PR.
ALTER TABLE factory_events ADD COLUMN ticket_id uuid
    REFERENCES factory_tickets(id) ON DELETE CASCADE;
UPDATE factory_events e SET ticket_id = t.id
FROM factory_tickets t WHERE t.run_id = e.run_id AND e.kind = 'pr_retired';
DROP INDEX factory_events_pr_retired_once;
CREATE UNIQUE INDEX factory_events_pr_retired_once ON factory_events (ticket_id)
    WHERE kind = 'pr_retired';
