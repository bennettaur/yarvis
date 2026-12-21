-- The images container builders run from: the base image (image = 'base')
-- and one layer per repo (image = 'repo', repo_id set). The image itself
-- lives in the machine's `container` runtime, which every app instance
-- shares, so a build claims its row first and only one runs per image.
-- build_id names the build holding the claim; a claim older than an hour
-- is taken over, since its server likely died. tag and base_commit are the
-- last image that built, kept while a rebuild runs or after one fails.
-- output is the build's last lines, redacted.
CREATE TABLE factory_container_images (
    key text PRIMARY KEY,
    image text NOT NULL CHECK (image IN ('base', 'repo')),
    repo_id uuid UNIQUE REFERENCES repos(id) ON DELETE CASCADE,
    status text NOT NULL CHECK (status IN ('building', 'ready', 'failed')),
    build_id uuid,
    tag text,
    base_commit text,
    started_at timestamp with time zone,
    finished_at timestamp with time zone,
    output text NOT NULL DEFAULT '',
    error text,
    CHECK ((image = 'repo') = (repo_id IS NOT NULL))
);
