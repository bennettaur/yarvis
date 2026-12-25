-- The decision model's verdict on an approval's call, as {decision, reason},
-- shown with the question. NULL when the model wasn't asked.
ALTER TABLE heads_down_questions ADD COLUMN decision_review jsonb;
