-- Pausing one run, and notes the user leaves for a run.
--
-- A paused run keeps what it has running, but the engine starts nothing new
-- for it: no refine or build, no review attempt, no fix round and no ship
-- hand-off. Its step's time limit doesn't run while it is paused. 0136 is
-- left for the GitHub App identity migration on another branch.
ALTER TABLE factory_runs ADD COLUMN paused_at timestamptz;

-- The user's notes are `user_note` events. A step's brief or opening message
-- carries the notes after this point and moves it on, as does a note typed
-- straight into a live session.
ALTER TABLE factory_runs ADD COLUMN notes_read_through timestamptz;
