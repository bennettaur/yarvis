-- Files and folders whose changes always go to the user, whatever the
-- factory's reviewer says. Paths from the repo's root.
ALTER TABLE repos ADD COLUMN protected_paths text[] DEFAULT '{}' NOT NULL;
