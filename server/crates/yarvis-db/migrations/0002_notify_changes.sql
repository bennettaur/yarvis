-- Tells every server LISTENing (yarvis-server's db_notify.rs) that a row
-- changed, whichever process wrote it. The channel is `yarvis_<table>`; the
-- prefix keeps it apart from other apps' channels on a shared server.
--
-- For tables whose listeners only need to know that something changed. The
-- payload is the table's schema, so a listener can ignore other instances'
-- and test schemas' notices on a shared database.
--
-- Row-level, so a statement that changes nothing sends nothing. Postgres
-- delivers identical notices from one transaction once.
CREATE FUNCTION notify_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('yarvis_' || TG_TABLE_NAME, TG_TABLE_SCHEMA);
  RETURN NULL;
END;
$$;

CREATE TRIGGER alarms_notify_change
AFTER INSERT OR UPDATE OR DELETE ON alarms
FOR EACH ROW EXECUTE FUNCTION notify_change();
