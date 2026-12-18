-- When each server instance last ran the factory's tick. A build container
-- belongs to the instance whose bridge and session reach it; the tick that
-- reconciles containers removes another instance's in-flight ones only once
-- that instance hasn't ticked for a day.
CREATE TABLE factory_instance_ticks (
    instance text PRIMARY KEY,
    last_tick_at timestamp with time zone NOT NULL
);

-- One random id for this database. Build containers carry it as a label, so
-- a server on another database that shares the machine's `container`
-- runtime never takes them for its own.
CREATE TABLE factory_database_id (
    id uuid PRIMARY KEY,
    singleton boolean NOT NULL DEFAULT true UNIQUE CHECK (singleton)
);
INSERT INTO factory_database_id (id) VALUES (gen_random_uuid());
