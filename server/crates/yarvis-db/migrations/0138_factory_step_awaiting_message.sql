-- A step whose session hasn't yet been sent the message that starts it: a new
-- step's brief or kick-off, or the answer that resumes it. A note typed in
-- that gap would reach the session ahead of the message, so live notes skip
-- such a step until the message has gone.
ALTER TABLE factory_steps ADD COLUMN awaiting_message boolean NOT NULL DEFAULT false;
