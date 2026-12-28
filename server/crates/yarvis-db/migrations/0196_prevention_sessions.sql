-- A suggestion the user sent to a session, and the workspace it runs in.
ALTER TABLE prevention_suggestions
    ADD COLUMN workspace_id uuid REFERENCES workspaces (id) ON DELETE SET NULL,
    DROP CONSTRAINT prevention_suggestions_status_check,
    ADD CONSTRAINT prevention_suggestions_status_check
        CHECK (status IN ('pending', 'started', 'dismissed'));
