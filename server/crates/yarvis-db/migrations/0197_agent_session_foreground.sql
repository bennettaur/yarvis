-- Whether the session's process held its terminal's foreground when it registered. An agent team's
-- split-pane teammates register under the lead's terminal without running in it. Null when the
-- server couldn't tell, and on older rows.
ALTER TABLE workspace_agent_sessions ADD COLUMN in_foreground boolean;
