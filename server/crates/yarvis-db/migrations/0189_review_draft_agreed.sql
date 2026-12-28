-- Whether the reviewer ever accepted the draft. Unlike outcome, it stays when a push changes the
-- line and reopens the draft, so the second opinion can't fold what they agreed with.
ALTER TABLE review_drafts ADD COLUMN agreed boolean DEFAULT false NOT NULL;
UPDATE review_drafts SET agreed = true WHERE outcome IN ('accepted', 'edited');
