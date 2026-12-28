-- Yes/no questions the user wrote about changes to the repo, for the decision
-- model to answer: [{ "name", "question", "paths" }].
ALTER TABLE repos ADD COLUMN decision_checks jsonb DEFAULT '[]'::jsonb NOT NULL;
