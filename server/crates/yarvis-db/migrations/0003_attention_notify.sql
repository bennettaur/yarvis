-- Live updates for attention items, like `notify_change()` (0002) but with
-- the row's id after the schema (`<schema>:<id>`): the stream sends each
-- changed item to open clients, so it has to know which one. Only the id
-- goes in, since a NOTIFY payload is capped at 8000 bytes and an item's
-- payload column can be larger; listeners read the row back.
--
-- One notice per row, so a statement touching many rows sends many.
-- yarvis-server's attention hub drains them and reads the rows in one query.
--
-- Works on any table with an `id` column, for inserts, updates and deletes
-- (a delete sends the removed row's id).
CREATE FUNCTION notify_row_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify(
    'yarvis_' || TG_TABLE_NAME,
    TG_TABLE_SCHEMA || ':' || (COALESCE(NEW, OLD)).id::text
  );
  RETURN NULL;
END;
$$;

CREATE TRIGGER attention_items_notify_change
AFTER INSERT OR UPDATE ON attention_items
FOR EACH ROW EXECUTE FUNCTION notify_row_change();
