-- no-transaction
-- `idx_item_content_sitemap` serves what this index did (BG11 part 5c). Only the
-- sitemap reads it, whose statements say `kind = 0`.
--
-- CONCURRENTLY, alone in this no-transaction file, so it blocks no write.
-- trovato:contract 0.107.0: no read or write of that release depends on this index, which was made after it; an index only makes a read faster
DROP INDEX CONCURRENTLY IF EXISTS idx_item_no_profile_sitemap;
