-- What the PR's code does that no criterion or word of the user's asked for, as a list of
-- {behaviour, path, line, minor}. NULL on reviews from before it was worked out.
ALTER TABLE factory_pr_reviews ADD COLUMN uncovered jsonb;
-- The rest of what it does, each with the criteria or the user's sentence that asks for it.
ALTER TABLE factory_pr_reviews ADD COLUMN covered jsonb;
-- What the agents that list those behaviours couldn't cover, as a list of sentences.
ALTER TABLE factory_pr_reviews ADD COLUMN ledger_notes jsonb;
-- Which files those agents saw with their comments, as a sentence.
ALTER TABLE factory_pr_reviews ADD COLUMN comments_note text;
