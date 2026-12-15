-- A line's feeder: tickets it queued on its own, the issues Yarvis's own
-- tools opened or an unwatched turn edited, and why the feeder passed an
-- issue over.

-- Who queued a run. A fed run waits for the user to start it while
-- awaiting_confirm is set, when its line confirms fed tickets. The source_*
-- columns are what the feeder read about the issue, shown on its Start
-- request.
ALTER TABLE factory_runs
    ADD COLUMN queued_by text NOT NULL DEFAULT 'user'
        CHECK (queued_by IN ('user', 'feeder')),
    ADD COLUMN awaiting_confirm boolean NOT NULL DEFAULT false,
    ADD COLUMN source_author text,
    ADD COLUMN source_opened_at timestamp with time zone,
    ADD COLUMN source_edited_at timestamp with time zone;

-- Issues opened through Yarvis's issue tools, and where the call came from.
-- An issue opened by a heads-down pass, a specialist or a scheduled task
-- carries the user's login on GitHub, so this is how the feeder tells it
-- apart. An untrusted create is written before the GitHub call with no
-- number, and the number is filled in after, so a create whose answer was
-- lost still holds the feeder back: issues with its title until it is
-- resolved or a week old, and any issue for an hour. github_repo_id is
-- GitHub's id for the repo when known, which a rename doesn't change.
CREATE TABLE factory_created_issues (
    id bigserial PRIMARY KEY,
    repo_id uuid NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    number integer,
    github_repo_id bigint,
    origin text NOT NULL
        CHECK (origin IN ('chat', 'confirmed', 'chat-unconfirmed', 'pass', 'specialist',
                          'scheduled-task')),
    -- The title asked for, kept while the number is unknown.
    title text,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
CREATE INDEX factory_created_issues_github
    ON factory_created_issues (github_repo_id, number) WHERE github_repo_id IS NOT NULL;
CREATE UNIQUE INDEX factory_created_issues_number
    ON factory_created_issues (repo_id, number) WHERE number IS NOT NULL;
CREATE INDEX factory_created_issues_pending
    ON factory_created_issues (repo_id, created_at) WHERE number IS NULL;

-- Issues an unwatched turn edited through Yarvis's issue tools, keeping the
-- least-trusted origin. GitHub shows the edit as the user's, so the feeder
-- reads this instead. Trusted origins aren't recorded.
CREATE TABLE factory_issue_edits (
    repo_id uuid NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    number integer NOT NULL,
    github_repo_id bigint,
    origin text NOT NULL
        CHECK (origin IN ('chat-unconfirmed', 'pass', 'specialist', 'scheduled-task')),
    edited_at timestamp with time zone DEFAULT now() NOT NULL,
    PRIMARY KEY (repo_id, number)
);
CREATE INDEX factory_issue_edits_github
    ON factory_issue_edits (github_repo_id, number) WHERE github_repo_id IS NOT NULL;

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
