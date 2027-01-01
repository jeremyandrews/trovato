-- no-transaction
-- Each comment has its own search entry, 5 of 8: the index a search finds them by.
--
-- On every comment and not on the published ones: the entry of one that nobody sees
-- is empty and adds no word, and a listing of comments that a moderator searches
-- uses it too. After the entries are written, since an index is built faster than it
-- is filled.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not block
-- writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_comment_words`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_comment_words
    ON item USING gin (search_vector) WHERE kind = 1;
