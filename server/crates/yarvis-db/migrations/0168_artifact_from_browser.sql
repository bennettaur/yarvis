-- Whether an artifact may quote the user's signed-in browser, so a chat that
-- reads it later can't put that text in a web search.
ALTER TABLE artifacts ADD COLUMN from_browser boolean DEFAULT false NOT NULL;
