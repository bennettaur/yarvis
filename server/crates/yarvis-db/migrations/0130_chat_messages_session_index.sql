-- Every chat turn reads its session's messages in order, and the table had
-- no index but its primary key, so each read scanned every chat's messages.
CREATE INDEX IF NOT EXISTS chat_messages_session_created_idx
    ON chat_messages USING btree (session_id, created_at);
