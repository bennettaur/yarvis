-- When the user stopped the run's container session from its agent tab. The
-- factory's keep-alive leaves the run alone while it is set; starting the
-- session from the tab again clears it.
ALTER TABLE factory_runs ADD COLUMN container_session_stopped_at timestamp with time zone;
