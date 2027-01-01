-- no-transaction
-- Each comment has its own search entry, 1 of 9: the words of everything but
-- comments (BG11 part 11, docs/design/everything-is-an-item.md).
--
-- The comments are about to have words of their own, in an index of their own.
-- This one takes the place of `idx_item_listed_search`, which would hold them too,
-- and every search of the content would read past them. It holds what hangs on no
-- other item, which comments and translations do. PostgreSQL uses it where a statement
-- says `kind = 0`, in a literal, as the release before this one does, or `host_id IS NULL`.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not block
-- writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_words`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_words
    ON item USING gin (search_vector) WHERE kind = 0 OR host_id IS NULL;
