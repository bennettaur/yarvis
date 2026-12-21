-- The workspace list's agent activity indicator reads each running
-- workspace's latest attention items every few seconds, and no index covered
-- a lookup by workspace, so each read scanned and sorted the whole table.
CREATE INDEX IF NOT EXISTS attention_workspace_seq_idx
    ON attention_items USING btree (workspace_id, seq);
