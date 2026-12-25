-- What each chat turn's model calls used. A heads-down pass's turns are the
-- ones in its chat session. Agent runs keep their own count in agent_runs.
CREATE TABLE chat_turn_usage (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    session_id uuid REFERENCES chat_sessions (id) ON DELETE SET NULL,
    model text NOT NULL,
    steps integer NOT NULL,
    -- Includes the cache reads and writes.
    input_tokens bigint NOT NULL,
    output_tokens bigint NOT NULL,
    cache_read_tokens bigint NOT NULL,
    cache_write_tokens bigint NOT NULL,
    -- NULL when the turn ended before the model said or called anything.
    first_token_ms integer,
    -- The most on any one step.
    tools_offered integer NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX chat_turn_usage_session_idx ON chat_turn_usage (session_id);
