-- The factory: a queue of tickets, each worked by a builder session in a
-- workspace of its own until it has a PR for the user to review.
--
-- `source_title` and `source_body` are a copy of the ticket taken when it was
-- queued. The builder's brief is built from that copy, so an edit made to the
-- ticket after it was queued never reaches the builder.
CREATE TABLE factory_runs (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    repo_id uuid NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    source_kind text NOT NULL,
    source_number integer NOT NULL,
    source_title text NOT NULL,
    source_body text NOT NULL,
    source_url text NOT NULL,
    -- `queued`, `building`, `pr_open`, `failed` or `cancelled`.
    status text DEFAULT 'queued'::text NOT NULL,
    -- Higher runs first; ties go to the lower position.
    priority integer DEFAULT 0 NOT NULL,
    position double precision NOT NULL,
    workspace_id uuid REFERENCES workspaces(id) ON DELETE SET NULL,
    pr_number integer,
    pr_url text,
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    started_at timestamp with time zone,
    finished_at timestamp with time zone,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

-- One live run per ticket. A finished one doesn't block queueing it again.
CREATE UNIQUE INDEX factory_runs_live_source_idx
    ON factory_runs (repo_id, source_kind, source_number)
    WHERE status IN ('queued', 'building');

CREATE INDEX factory_runs_queue_idx
    ON factory_runs (status, priority DESC, position);

-- What happened to a run, newest last, for the run's timeline.
CREATE TABLE factory_events (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES factory_runs(id) ON DELETE CASCADE,
    kind text NOT NULL,
    detail text,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE INDEX factory_events_run_idx ON factory_events (run_id, created_at);

CREATE TRIGGER factory_runs_notify_change
AFTER INSERT OR UPDATE OR DELETE ON factory_runs
FOR EACH ROW EXECUTE FUNCTION notify_change();
