-- A shaping run turns a pitch or a feature into a requirements doc, in one
-- agent session the user talks to. It is not a queue item: it names no line
-- and no repo.
CREATE TABLE factory_shaping_runs (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    kind text NOT NULL CHECK (kind IN ('pitch', 'feature')),
    title text NOT NULL,
    -- The user's own words, which open the session.
    pitch text NOT NULL,
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'done')),
    workspace_id uuid UNIQUE REFERENCES workspaces(id) ON DELETE SET NULL,
    -- URLs the user typed, normalized. The session may fetch these without
    -- asking.
    typed_urls text[] NOT NULL DEFAULT '{}',
    -- The requirements doc, copied when the workspace is archived. Until then
    -- it lives in the workspace.
    doc text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);

-- Set when the factory creates a shaping run's workspace, before a session
-- can start in it, so its settings are written with the web fetch hooks.
ALTER TABLE workspaces ADD COLUMN shaping boolean NOT NULL DEFAULT false;
