-- Whether the pass was shown a comment on a work stream. Kept on the pass
-- because clearing old work deletes the comments.
ALTER TABLE heads_down_passes
    ADD COLUMN had_comments boolean NOT NULL DEFAULT false;
-- Which earlier passes saw one isn't recorded, so one read comment marks them all.
UPDATE heads_down_passes SET had_comments = true
WHERE EXISTS (
    SELECT 1 FROM heads_down_messages WHERE stream_id IS NOT NULL AND seen_at IS NOT NULL
);
