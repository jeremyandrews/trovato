-- no-transaction
-- The words of content (BG11 part 5c): what the site's search reads, for a visitor
-- and for an administrator.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_content_words`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_content_words
    ON item USING gin (search_vector) WHERE kind = 0;
