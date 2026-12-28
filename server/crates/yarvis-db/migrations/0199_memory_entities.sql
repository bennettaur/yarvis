-- The people, projects, repos and other things memories are about. An entity's
-- names and keys are the ones its memories give it, so forgetting a memory
-- also forgets what it called things. The types are checked in Rust
-- (EntityType), so adding one needs no migration.
CREATE TABLE entities (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    type text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- One thing a memory names.
CREATE TABLE memory_entities (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    memory_id uuid NOT NULL REFERENCES memories (id) ON DELETE CASCADE,
    -- NULL while it isn't known which entity the memory means.
    entity_id uuid REFERENCES entities (id),
    -- What this memory calls it, which can differ from the entity's type.
    type text NOT NULL,
    name text NOT NULL,
    -- A ticket key, an owner/name repo or a link without the parts that can
    -- hold a secret (EntityKey).
    key text,
    -- The link lost its query or fragment, so another page can have this key.
    key_shortened boolean NOT NULL DEFAULT false
);

CREATE INDEX memory_entities_memory_idx ON memory_entities (memory_id);
CREATE INDEX memory_entities_entity_idx ON memory_entities (entity_id);
-- Hash indexes, since a B-tree refuses a very long name or link.
CREATE INDEX memory_entities_name_idx ON memory_entities USING hash (lower(name));
CREATE INDEX memory_entities_key_idx ON memory_entities USING hash (lower(key));
