-- What a review of a coding session's own commit found before its PR was
-- opened, and what the session said about each finding. The finding is kept
-- whole, so an answer still reads as a labelled example once its run is gone;
-- the workspace isn't referenced for the same reason.
CREATE TABLE review_findings (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    workspace_id uuid NOT NULL,
    -- The PR ref key without its number, such as `gh:owner/repo`, in lower case.
    repo text NOT NULL,
    branch text NOT NULL,
    commit_sha text NOT NULL,
    section text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('finding', 'gap', 'claim', 'concern')),
    severity text NOT NULL CHECK (severity IN ('high', 'medium', 'low')),
    -- Hash of the path, line and title: the same finding read twice is one row.
    fingerprint text NOT NULL,
    finding jsonb NOT NULL,
    answer text CHECK (answer IN ('fixed', 'disagree')),
    reason text,
    -- The answered question in which the user agreed to go past a high finding.
    question_id uuid REFERENCES agent_questions (id) ON DELETE SET NULL,
    answered_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((answer IS NULL) = (answered_at IS NULL)),
    CHECK (answer IS DISTINCT FROM 'disagree' OR reason IS NOT NULL)
);

CREATE UNIQUE INDEX review_findings_place_idx
    ON review_findings (workspace_id, repo, branch, commit_sha, section, kind, fingerprint);
CREATE INDEX review_findings_answered_idx
    ON review_findings (repo, branch, answered_at DESC) WHERE answer IS NOT NULL;
