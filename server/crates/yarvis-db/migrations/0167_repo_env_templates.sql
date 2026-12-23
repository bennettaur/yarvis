-- A repo's env template: KEY=op://vault/item/field and KEY=plain value lines.
-- What a reference points to is never stored.
ALTER TABLE repos ADD COLUMN env_template text;
-- Where the filled file goes, relative to the worktree. NULL is `.env`.
ALTER TABLE repos ADD COLUMN env_path text;
-- Minutes until a filled file is removed. NULL keeps it until archive.
ALTER TABLE repos ADD COLUMN env_ttl_minutes integer;

-- The env file Yarvis wrote into a workspace repo's worktree.
CREATE TABLE workspace_env_files (
    workspace_repo_id uuid PRIMARY KEY REFERENCES workspace_repos(id) ON DELETE CASCADE,
    path text NOT NULL,
    -- Repeated on the file's first line, so only a file Yarvis wrote is removed.
    marker uuid NOT NULL,
    written_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone
);
