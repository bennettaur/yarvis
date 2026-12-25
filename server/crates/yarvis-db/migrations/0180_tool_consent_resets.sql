-- Consent a tool lost when its server redefined it, so the user can be told
-- and allow it again.
ALTER TABLE agent_tools
    ADD COLUMN reset_chat boolean DEFAULT false NOT NULL,
    ADD COLUMN reset_heads_down boolean DEFAULT false NOT NULL;

-- What the user set on an MCP tool its server stopped listing. The tool gets it
-- back if it returns, its consent only when it returns unchanged.
CREATE TABLE dropped_agent_tools (
    tool_id text PRIMARY KEY,
    server_id uuid,
    name text NOT NULL,
    description text NOT NULL,
    input_schema jsonb,
    policy tool_policy NOT NULL,
    approval tool_approval NOT NULL,
    unattended boolean NOT NULL,
    reset_chat boolean NOT NULL,
    reset_heads_down boolean NOT NULL
);
