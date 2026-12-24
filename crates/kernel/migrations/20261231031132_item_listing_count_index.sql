-- no-transaction
-- The count of an item listing, from an index alone unless group rules or a
-- filter need the row (B507).
--
-- On a site where no plugin votes on item access a gather's total is one SQL
-- count over the whole listing. No index held every column that count reads
-- (the kind, status, stage and type of the row, its site, and its author for a
-- viewer who may see their own drafts), so it read the whole table: 90,910
-- buffers and 97 ms for a million items, which grows past the gather's ten
-- second timeout long before a hundred million.
--
-- Not partial on `status = 1`: an administrator's count has no status, and an
-- author's asks for their own drafts too. Low cardinality columns first and no
-- date, so equal entries are stored once: 32 MB for a million items by 100,000
-- authors. The page itself is read in order from `idx_item_created`.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_listing_count
    ON item (type, stage_id, status, tenant_id, author_id) WHERE kind = 0;
