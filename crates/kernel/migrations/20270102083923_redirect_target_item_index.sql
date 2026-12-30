-- no-transaction
-- BG15w: the redirects that send to an item, found when the item is deleted
-- (`ON DELETE CASCADE` looks them up for every item removed) and by the later
-- part that writes them on an alias change. Only rows with a target.
-- Built concurrently; a failed build leaves an INVALID index under this
-- name: DROP INDEX CONCURRENTLY idx_redirect_target_item, then rerun.
CREATE INDEX CONCURRENTLY idx_redirect_target_item
    ON redirect (target_item_id) WHERE target_item_id IS NOT NULL;
