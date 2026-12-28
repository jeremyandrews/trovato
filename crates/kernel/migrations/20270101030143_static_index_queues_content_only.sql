-- The static search index holds the site's content (BG11 part 5b).
--
-- A comment item already queued nothing. Now no item of another kind does: a
-- media item, a tag, a form submission or a profile is not a page a visitor
-- finds, and queuing it only made the next update look it up and drop it.
--
-- The trigger names stay, so the previous release keeps working over them: it
-- never put a tag, a form submission or a profile in the index, and a media
-- item it had put there is taken out below.
CREATE OR REPLACE TRIGGER item_search_index_queue_insert
    AFTER INSERT ON item FOR EACH ROW
    WHEN (NEW.kind = 0 AND NEW.status = 1
          AND NEW.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid)
    EXECUTE FUNCTION search_index_queue_item();
CREATE OR REPLACE TRIGGER item_search_index_queue_update
    AFTER UPDATE ON item FOR EACH ROW
    WHEN (NEW.kind = 0
          AND ((OLD.status = 1 AND OLD.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid)
               OR (NEW.status = 1 AND NEW.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid))
          AND OLD.* IS DISTINCT FROM NEW.*)
    EXECUTE FUNCTION search_index_queue_item();
CREATE OR REPLACE TRIGGER item_search_index_queue_delete
    AFTER DELETE ON item FOR EACH ROW
    WHEN (OLD.kind = 0 AND OLD.status = 1
          AND OLD.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid)
    EXECUTE FUNCTION search_index_queue_item();

-- An item of another kind with a page in the index (a media item published
-- content uses was open to visitors, so it had one) leaves it at the next
-- update: a queued delete, op 2. No later write of the item would say so.
SELECT search_index_queue_put(i.id, i.language, 2::smallint, 'item')
FROM item i
WHERE i.kind <> 0 AND EXISTS (SELECT 1 FROM search_page p WHERE p.item_id = i.id);
