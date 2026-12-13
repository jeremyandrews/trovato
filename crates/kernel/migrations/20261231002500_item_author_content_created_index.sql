-- no-transaction
-- A published author's newest content items (BG11 part 5a).
--
-- Gathers now add `item.kind = 0` to every item query (item kinds, see
-- 20261231002407_item_kinds.sql). The keyed page of a follow feed reads
-- `idx_item_author_published_created` (20261231000200) index only; the extra
-- condition on a column that index does not hold made the planner leave it for
-- `idx_item_author` and a sort. This index carries the condition in its
-- predicate, so the keyed page reads it index only again. The older index stays
-- for queries that ask for another kind; the partial indexes of the other
-- listings are part 5c.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_author_content_created
    ON item (author_id, created DESC, id DESC) WHERE status = 1 AND kind = 0;
