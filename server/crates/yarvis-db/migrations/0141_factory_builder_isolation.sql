-- Builder isolation: how a factory builder is kept away from the user's
-- credentials. `host` is today's builder; `locked` (Claude Code's sandbox,
-- locked down) and `container` (a Linux VM) come later.

-- The least isolation any run on this repo may build with, whatever its line
-- says. Null means no floor.
ALTER TABLE repos ADD COLUMN min_builder_isolation text
    CHECK (min_builder_isolation IN ('host', 'locked', 'container'));
-- Whether the repo can build and test on Linux. `container` is refused for a
-- repo without it.
ALTER TABLE repos ADD COLUMN container_builds boolean DEFAULT false NOT NULL;

-- The mode the run's build started with: the stricter of its line snapshot's
-- and the repo floor. Null on runs that never built, and on runs from before
-- this existed, which built on the host.
ALTER TABLE factory_runs ADD COLUMN builder_isolation text
    CHECK (builder_isolation IN ('host', 'locked', 'container'));
