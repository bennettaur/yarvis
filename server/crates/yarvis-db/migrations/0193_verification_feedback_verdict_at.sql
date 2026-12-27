-- When the verdict was given. updated_at also moves when the reviewer posts or asks about the item,
-- so it can't say which came last. Null on older rows, where updated_at is the closest there is.
ALTER TABLE verification_feedback ADD COLUMN verdict_at timestamptz;
