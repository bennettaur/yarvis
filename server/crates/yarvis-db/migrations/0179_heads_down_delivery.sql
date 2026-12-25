-- When a pass that finished had the user's answer or dismissal in its prompt.
-- `shown_at` alone means only passes that didn't finish have had it.
ALTER TABLE heads_down_questions
    ADD COLUMN dismissed_at timestamptz,
    ADD COLUMN shown_at timestamptz,
    ADD COLUMN delivered_at timestamptz,
    -- When to next try saving the answer as a decision memory; NULL once saved.
    ADD COLUMN decision_due_at timestamptz;

-- An answer no pass got through since stays undelivered, so the next one sees
-- it. A stopped pass has no error either, only this sleep_reason.
UPDATE heads_down_questions q SET
    shown_at = (SELECT min(p.started_at) FROM heads_down_passes p WHERE p.started_at > q.answered_at),
    delivered_at = (
        SELECT min(p.finished_at) FROM heads_down_passes p
        WHERE p.started_at > q.answered_at AND p.finished_at IS NOT NULL AND p.error IS NULL
          AND p.sleep_reason IS DISTINCT FROM 'stopped by you'
          AND p.sleep_reason IS DISTINCT FROM 'reached the stop time')
WHERE q.status = 'answered';

CREATE INDEX heads_down_questions_decision_due_idx
    ON heads_down_questions (decision_due_at) WHERE decision_due_at IS NOT NULL;

-- For heads-down wake-ups only: how many passes have been given the row, and
-- when one of them finished.
ALTER TABLE chat_scheduled_tasks
    ADD COLUMN wake_deliveries integer NOT NULL DEFAULT 0,
    ADD COLUMN delivered_at timestamptz;

UPDATE chat_scheduled_tasks SET delivered_at = fired_at, wake_deliveries = 1
WHERE wakes_pass AND status = 'fired';
