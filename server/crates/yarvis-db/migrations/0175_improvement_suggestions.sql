-- What Yarvis suggested to help it do its work: a new specialist, a change to
-- something it has, or a tool it lacks. Dismissed rows are kept, so the same
-- idea isn't suggested again.
CREATE TABLE improvement_suggestions (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    kind text NOT NULL CHECK (kind IN ('specialist', 'improvement', 'tool')),
    title text NOT NULL,
    reason text NOT NULL,
    -- The drafted specialist: name, description, tools and prompt.
    specialist jsonb,
    -- Whether the chat that suggested it had read text other people wrote.
    from_outside_content boolean NOT NULL,
    suggested_by text NOT NULL CHECK (suggested_by IN ('chat', 'heads-down')),
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'accepted', 'dismissed')),
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    decided_at timestamp with time zone,
    CHECK ((kind = 'specialist') = (specialist IS NOT NULL))
);
