-- How much harm an MCP tool can do. The rating the app suggests is worked out
-- from the tool when it is read; only what can't be is stored.
CREATE TYPE tool_risk AS ENUM ('read', 'write', 'high');

ALTER TABLE agent_tools
    -- NULL until a sync records them, `{}` when the server gave none.
    ADD COLUMN annotations jsonb,
    -- The decision model's opinion, which can only raise the suggestion.
    ADD COLUMN risk_model tool_risk,
    -- The rating the user confirmed.
    ADD COLUMN risk_confirmed tool_risk;

ALTER TABLE dropped_agent_tools
    ADD COLUMN annotations jsonb,
    ADD COLUMN risk_model tool_risk,
    ADD COLUMN risk_confirmed tool_risk;

-- MCP servers the user trusts, as they were reached when the user said so.
CREATE TABLE trusted_mcp_servers (
    server_id uuid PRIMARY KEY,
    endpoint_hash text NOT NULL,
    trusted_at timestamp with time zone DEFAULT now() NOT NULL
);

-- The definition an approval was raised for, so "always allow" can refuse one
-- that has changed since.
ALTER TABLE heads_down_questions ADD COLUMN tool_hash text;
