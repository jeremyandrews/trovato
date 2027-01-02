-- no-transaction
-- The sitemap (BG11 part 5c): a chunk and the walk that finds where each chunk
-- starts, both from this index alone. A scan reads from an index alone only where
-- the index holds or implies every condition, so it says `kind = 0` as they do.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_content_sitemap`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_content_sitemap
    ON item (tenant_id, stage_id, changed DESC, id DESC) INCLUDE (type)
    WHERE status = 1 AND kind = 0;
