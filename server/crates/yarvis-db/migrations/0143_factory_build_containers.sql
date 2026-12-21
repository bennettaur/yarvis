-- One random id for this database, in exactly one row (the singleton
-- column can only be true, and only once). Build containers carry it as a
-- label, so a server on another database that shares the machine's
-- `container` runtime never takes them for its own. A database restored
-- from another's dump keeps that one's id, and with it its containers.
CREATE TABLE factory_database_id (
    id uuid PRIMARY KEY,
    singleton boolean NOT NULL DEFAULT true UNIQUE CHECK (singleton)
);
INSERT INTO factory_database_id (id) VALUES (gen_random_uuid());

-- When each server instance on this database was last seen, written every
-- minute by every instance whether or not it holds the factory's lease. A
-- build container belongs to the instance whose bridge and session reach
-- it; the reconcile removes another instance's in-flight containers only
-- once that instance hasn't been seen for a day.
CREATE TABLE factory_instance_heartbeats (
    instance text NOT NULL,
    database_id uuid NOT NULL REFERENCES factory_database_id(id),
    last_seen timestamp with time zone NOT NULL,
    PRIMARY KEY (instance, database_id)
);
