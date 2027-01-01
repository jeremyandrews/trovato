-- no-transaction
-- Each comment has its own search entry, 2 of 9: `idx_item_words` serves what
-- this index did. It goes before the comments are written, so that it is not
-- filled with their words first.
--
-- CONCURRENTLY, alone in this no-transaction file, so it blocks no write.
-- trovato:contract 0.107.0: every search of content reads idx_item_words; dropping an index breaks no statement, and 0.107.0 never reads this schema, which holds later `_incompatible_` migrations
DROP INDEX CONCURRENTLY IF EXISTS idx_item_listed_search;
