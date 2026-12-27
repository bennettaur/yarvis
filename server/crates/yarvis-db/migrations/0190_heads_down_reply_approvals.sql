-- An approval asked for because a post didn't match the reply the user had
-- approved names that reply here. Approving it withdraws the reply's go-ahead,
-- so one reply can't end up as two posts.
ALTER TABLE heads_down_questions
    ADD COLUMN replaces_question_id uuid
        REFERENCES heads_down_questions(id) ON DELETE SET NULL;
