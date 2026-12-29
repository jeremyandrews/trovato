-- no-transaction
-- `idx_item_listed_author_published` serves what this index did, without translations
-- (BG167). It is built by the file before this one.
--
-- CONCURRENTLY, alone in this no-transaction file, so it blocks no write.
-- trovato:contract 0.107.0: every listing of this release reads idx_item_listed_author_published; dropping an index breaks no statement, and 0.107.0 never reads this schema, which holds later `_incompatible_` migrations
DROP INDEX CONCURRENTLY IF EXISTS idx_item_author_published_created;
