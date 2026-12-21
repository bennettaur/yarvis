-- The page address the key was registered from, the only one it may sign from.
-- NULL on a key registered before this column existed, which can't sign or be
-- exported until it is registered again.
ALTER TABLE security_keys ADD COLUMN origin TEXT;
