-- no-transaction
-- No statement reads this index (BG11 part 5c): it was kept for gathers that name
-- profiles, and a gather never sorts by title in this order. The two statements that
-- do say `kind = 0` and read `idx_item_content_title`.
--
-- CONCURRENTLY, alone in this no-transaction file, so it blocks no write.
-- trovato:contract 0.107.0: no read or write of that release depends on this index, which was made after it; an index only makes a read faster
DROP INDEX CONCURRENTLY IF EXISTS idx_item_listed_title;
