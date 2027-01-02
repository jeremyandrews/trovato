-- no-transaction
-- `idx_item_content_title` serves what this index did (BG11 part 5c). Two
-- statements sort by title so, the admin content list and the search for a page in
-- a menu link's form, and both say `kind = 0`.
--
-- CONCURRENTLY, alone in this no-transaction file, so it blocks no write.
-- trovato:contract 0.107.0: no read or write of that release depends on this index, which was made after it; an index only makes a read faster
DROP INDEX CONCURRENTLY IF EXISTS idx_item_no_profile_title;
