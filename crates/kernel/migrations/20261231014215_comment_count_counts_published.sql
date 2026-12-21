-- item.comment_count counts published comments only (BG27ga). The count is
-- shown to every reader (a front page's "n comments", "Most discussed this
-- week"), so a comment waiting in moderation, unpublished or marked spam
-- must not raise it. The trigger counted every insert and delete whatever
-- the status and ignored a status change.
--
-- Expand then contract: no column changes. The previous release reads the
-- same column and writes comments through the same trigger.

CREATE OR REPLACE FUNCTION update_item_comment_count()
RETURNS TRIGGER AS $$
BEGIN
    IF TG_OP IN ('INSERT', 'UPDATE') AND NEW.status = 1 THEN
        UPDATE item SET comment_count = comment_count + 1 WHERE id = NEW.item_id;
    END IF;
    IF TG_OP IN ('DELETE', 'UPDATE') AND OLD.status = 1 THEN
        UPDATE item SET comment_count = comment_count - 1 WHERE id = OLD.item_id;
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

-- Insert and delete keep their trigger; a change of status or item gets
-- its own, which fires only when one of them changes.
CREATE OR REPLACE TRIGGER trigger_update_comment_count_on_change
AFTER UPDATE OF status, item_id ON comment
FOR EACH ROW
WHEN (OLD.status IS DISTINCT FROM NEW.status OR OLD.item_id IS DISTINCT FROM NEW.item_id)
EXECUTE FUNCTION update_item_comment_count();

-- Counts written before this migration included every status.
UPDATE item i
SET comment_count = c.published
FROM (
    SELECT i2.id, COUNT(c2.id) FILTER (WHERE c2.status = 1)::int AS published
    FROM item i2
    LEFT JOIN comment c2 ON c2.item_id = i2.id
    GROUP BY i2.id
) c
WHERE c.id = i.id
  AND i.comment_count <> c.published;
