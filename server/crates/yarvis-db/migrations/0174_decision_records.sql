-- What the decision model answered for the uses with a trial mode, so
-- Settings can compare it with what really happened. The text it judged is
-- read from the row it was about, never copied, so deleting that row (a
-- forgotten memory, a deleted chat) deletes the record with it.
CREATE TABLE decision_records (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    decision text NOT NULL
        CHECK (decision IN ('attention-triage', 'memory-save', 'memory-replace')),
    mode text NOT NULL CHECK (mode IN ('trial', 'on')),
    -- NULL when the model gave no usable answer; `reason` then says why.
    choice text,
    reason text NOT NULL,
    acted boolean NOT NULL,
    elapsed_ms integer NOT NULL,
    attention_item_id uuid REFERENCES attention_items (id) ON DELETE CASCADE,
    message_id uuid REFERENCES chat_messages (id) ON DELETE CASCADE,
    -- The memory being written, and the stored one it was judged to replace.
    memory_id uuid REFERENCES memories (id) ON DELETE CASCADE,
    old_memory_id uuid REFERENCES memories (id) ON DELETE CASCADE,
    -- Whether the assistant saved a memory itself on the judged turn.
    turn_saved boolean,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX decision_records_recent_idx ON decision_records (decision, created_at DESC);
-- By mode too: an instance on trial must not take the place of one that is on.
CREATE UNIQUE INDEX decision_records_attention_item_idx
    ON decision_records (attention_item_id, mode) WHERE attention_item_id IS NOT NULL;
CREATE UNIQUE INDEX decision_records_message_idx
    ON decision_records (message_id) WHERE message_id IS NOT NULL;
CREATE INDEX decision_records_memory_idx
    ON decision_records (memory_id) WHERE memory_id IS NOT NULL;
CREATE INDEX decision_records_old_memory_idx
    ON decision_records (old_memory_id) WHERE old_memory_id IS NOT NULL;

-- Set when the decision model judged the item not worth a notification. It
-- still shows in the attention bar like any other.
ALTER TABLE attention_items ADD COLUMN quiet boolean NOT NULL DEFAULT false;
