-- no-transaction
-- The promoted front page (BG11 part 5c): the sticky items first, then the newest.
-- No index had that order, so each view read and sorted every published item. It
-- holds the promoted items alone, a few pages.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_content_promoted`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_content_promoted
    ON item (sticky DESC, created DESC, id DESC)
    WHERE promote = 1 AND status = 1 AND kind = 0;
