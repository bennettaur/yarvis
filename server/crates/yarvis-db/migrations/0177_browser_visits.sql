-- Pages the user looked at in Chrome, sent by the extension when they turned
-- browsing history on in a profile. Kept out of `events`, because the
-- consolidation job sends that table to a model without being asked.
CREATE TABLE browser_visits (
    -- Made by the extension, which sends a page again while it stays in front.
    id uuid PRIMARY KEY,
    profile_id text NOT NULL,
    profile_name text NOT NULL,
    title text NOT NULL,
    -- Never holds a query string or fragment.
    url text NOT NULL,
    started_at timestamp with time zone NOT NULL,
    -- How long the page was in front.
    seconds integer NOT NULL CHECK (seconds >= 0)
);

CREATE INDEX browser_visits_started_at_idx ON browser_visits USING btree (started_at);
