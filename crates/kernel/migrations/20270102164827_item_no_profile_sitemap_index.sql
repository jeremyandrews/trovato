-- no-transaction
-- `idx_item_listed_sitemap` without profiles (BG11 part 14): the sitemap.
-- Every account has a profile, none is listed by what reads this, and there may
-- be many times more of them than of what is listed: a listing would walk past
-- all of them.
--
-- PostgreSQL uses it where the statement says `kind = 0`, `kind IN (0, 5)` or
-- `kind NOT IN (1, 4, 7, 8)` in a literal, as every listing that shows no
-- profile does (`content::kind`).
--
-- Built before the profiles there are to make (`profile_items_backfill`), so no
-- listing is slow meanwhile.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_no_profile_sitemap`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_no_profile_sitemap
    ON item (tenant_id, stage_id, changed DESC, id DESC) INCLUDE (type)
    WHERE status = 1 AND kind NOT IN (4, 8);
