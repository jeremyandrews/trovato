-- The static search index ignores the item field copy (TP13).
--
-- `item.filter_values` is a copy of some of an item's fields that the field
-- indexes read (`gather/field_index.rs`); it is not in the page. Filling it for
-- a type's existing items rewrote every one of them, and each published one was
-- queued for the static search index, whose next update then rebuilt pages
-- whose text had not changed. A write of the copy alone now queues nothing, as
-- a write of `search_vector` or `current_revision_id` alone already did.
--
-- Expand only: the function and the trigger keep their names, so the previous
-- release keeps working over them; its fill no longer queues either.

CREATE OR REPLACE FUNCTION search_index_queue_item() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- `search_vector` is not in the page: a comment write rewrites it, and
    -- queues the host itself, and a database search reindex leaves the static
    -- index alone. An item's page does not show which version is current, and
    -- `filter_values` is a copy of fields the page shows from `fields`.
    IF TG_OP = 'UPDATE'
       AND to_jsonb(OLD) - ARRAY['search_vector', 'current_revision_id', 'filter_values']
           = to_jsonb(NEW) - ARRAY['search_vector', 'current_revision_id', 'filter_values'] THEN
        RETURN NEW;
    END IF;
    IF TG_OP = 'DELETE' THEN
        PERFORM search_index_queue_put(OLD.id, OLD.language, 2::smallint, 'item');
        RETURN OLD;
    END IF;
    PERFORM search_index_queue_put(NEW.id, NEW.language, 1::smallint, 'item');
    RETURN NEW;
END;
$$;

-- The function is not called for a write of the copy alone. A write that
-- leaves the copy as it was, or changes `fields` with it (every save of a
-- marked field), is decided by the function as before; only one that changes
-- the copy and not `fields`, which is what a fill does, pays for comparing the
-- rest of the row here.
CREATE OR REPLACE TRIGGER item_search_index_queue_update
    AFTER UPDATE ON item FOR EACH ROW
    WHEN (NEW.kind = 0
          AND ((OLD.status = 1 AND OLD.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid)
               OR (NEW.status = 1 AND NEW.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid))
          AND OLD.* IS DISTINCT FROM NEW.*
          AND (OLD.filter_values IS NOT DISTINCT FROM NEW.filter_values
               OR OLD.fields IS DISTINCT FROM NEW.fields
               OR to_jsonb(OLD) - 'filter_values' IS DISTINCT FROM to_jsonb(NEW) - 'filter_values'))
    EXECUTE FUNCTION search_index_queue_item();
