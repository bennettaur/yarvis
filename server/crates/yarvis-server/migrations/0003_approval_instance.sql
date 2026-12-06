-- The instance that asked, so a restart denies only its own leftovers and
-- never an approval another instance on the same database is still waiting
-- on. NULL for rows written before this column existed.
ALTER TABLE approvals ADD COLUMN instance TEXT;
