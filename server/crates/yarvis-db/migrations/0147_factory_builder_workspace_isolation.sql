-- Set when the factory creates a build workspace, before any session can
-- start in it. Every agent session launched there gets this isolation,
-- whoever starts it, including after a crash before the run row names the
-- workspace. NULL for every workspace the factory didn't create to build in.
ALTER TABLE workspaces ADD COLUMN factory_builder_isolation text
    CHECK (factory_builder_isolation IN ('host', 'locked', 'container'));
