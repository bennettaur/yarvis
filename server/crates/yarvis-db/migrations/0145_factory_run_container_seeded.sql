-- When the run's build container got its checkout and home folder. Cleared
-- before a container is made and set only once both are in, so a container
-- left half-made (the server stopped mid-way) is recreated, not resumed.
ALTER TABLE factory_runs ADD COLUMN container_seeded_at timestamp with time zone;
