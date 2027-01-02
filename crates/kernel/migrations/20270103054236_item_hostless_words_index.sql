-- no-transaction
-- `idx_item_words` without the words `kind = 0 OR` in its condition (BG11 part 5c):
-- the same rows, since content hangs on no other item. A gather that names its
-- kinds and searches for words reads it, and asks for `host_id IS NULL`.
--
-- With those words PostgreSQL takes it for a search of content too, and prefers it
-- to `idx_item_content_words`: it counts the condition twice when it puts that
-- index together with `idx_item_listing_count`.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_hostless_words`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_hostless_words
    ON item USING gin (search_vector) WHERE host_id IS NULL;
