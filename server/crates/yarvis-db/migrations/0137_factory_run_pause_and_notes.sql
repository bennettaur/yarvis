-- Pausing one run, and notes the user leaves for a run.
--
-- A paused run keeps what it has running, but the engine starts nothing new
-- for it: no refine or build, no review attempt, no fix round and no ship
-- hand-off. It settles no review and takes no answers, and its step's time
-- limit doesn't run while it is paused.
ALTER TABLE factory_runs ADD COLUMN paused_at timestamptz;

-- The user's notes are `user_note` events. This is when the newest note a
-- session was given was left; notes after it are still to deliver.
ALTER TABLE factory_runs ADD COLUMN notes_read_through timestamptz;
