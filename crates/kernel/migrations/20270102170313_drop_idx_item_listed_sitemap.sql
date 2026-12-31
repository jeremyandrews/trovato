-- no-transaction
-- `idx_item_no_profile_sitemap` serves what this index did, without profiles
-- (BG11 part 14). It is built by the file before this one. Only the sitemap reads
-- it, whose statement says `kind = 0` in the build before this one too, so that
-- build uses the new one as well.
--
-- CONCURRENTLY, alone in this no-transaction file, so it blocks no write.
-- trovato:contract 0.107.0: the sitemap reads idx_item_no_profile_sitemap; dropping an index breaks no statement, and 0.107.0 never reads this schema, which holds later `_incompatible_` migrations
DROP INDEX CONCURRENTLY IF EXISTS idx_item_listed_sitemap;
