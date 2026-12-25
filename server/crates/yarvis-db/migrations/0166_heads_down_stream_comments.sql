-- A message left on one work stream rather than for the whole run.
ALTER TABLE heads_down_messages
    ADD COLUMN stream_id uuid REFERENCES work_streams(id) ON DELETE CASCADE;
CREATE INDEX heads_down_messages_stream_id_idx ON heads_down_messages (stream_id);
