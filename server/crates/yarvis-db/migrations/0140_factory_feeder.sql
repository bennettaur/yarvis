-- A line's feeder: tickets it queued on its own, the issues Yarvis's own
-- tools opened or an unwatched turn edited, and why the feeder passed an
-- issue over.

-- Who queued a run. A fed run waits for the user to start it while
-- awaiting_confirm is set, when its line confirms fed tickets.
ALTER TABLE factory_runs
    ADD COLUMN queued_by text NOT NULL DEFAULT 'user'
        CHECK (queued_by IN ('user', 'feeder')),
    ADD COLUMN awaiting_confirm boolean NOT NULL DEFAULT false;

-- Issues opened through Yarvis's issue tools, and where the call came from.
-- An issue opened by a heads-down pass, a specialist or a scheduled task
-- carries the user's login on GitHub, so this is how the feeder tells it
-- apart. repo is "owner/name", lower-case.
CREATE TABLE factory_created_issues (
    repo text NOT NULL,
    number integer NOT NULL,
    origin text NOT NULL
        CHECK (origin IN ('chat', 'confirmed', 'pass', 'specialist', 'scheduled-task')),
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    PRIMARY KEY (repo, number)
);

-- The issues a line's feeder last passed over, and why, for the Factory
-- page. Each feed replaces the line's rows.
CREATE TABLE factory_feed_skips (
    line_id text NOT NULL,
    repo_id uuid NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    number integer NOT NULL,
    title text NOT NULL,
    reason text NOT NULL,
    seen_at timestamp with time zone DEFAULT now() NOT NULL,
    PRIMARY KEY (line_id, repo_id, number)
);

-- Issues an unwatched turn edited through Yarvis's issue tools, latest edit
-- kept. GitHub shows the edit as the user's, so the feeder reads this
-- instead. Trusted origins aren't recorded.
CREATE TABLE factory_issue_edits (
    repo text NOT NULL,
    number integer NOT NULL,
    origin text NOT NULL
        CHECK (origin IN ('pass', 'specialist', 'scheduled-task')),
    edited_at timestamp with time zone DEFAULT now() NOT NULL,
    PRIMARY KEY (repo, number)
);
