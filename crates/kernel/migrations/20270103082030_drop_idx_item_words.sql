-- no-transaction
-- `idx_item_content_words` serves a search of content and `idx_item_hostless_words`
-- a gather that names its kinds (BG11 part 5c): between them, all this index did.
--
-- CONCURRENTLY, alone in this no-transaction file, so it blocks no write.
-- trovato:contract 0.107.0: no read or write of that release depends on this index, which was made after it; an index only makes a read faster
DROP INDEX CONCURRENTLY IF EXISTS idx_item_words;
