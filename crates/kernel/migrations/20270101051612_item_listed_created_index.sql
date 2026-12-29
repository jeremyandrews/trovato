-- no-transaction
-- `idx_item_created` without translations (BG167): every kind but translations by date. A
-- translation is listed by nobody, and there may be several for each item, so
-- it costs nothing here.
--
-- PostgreSQL uses it where the statement says `kind <> 8`, `kind = 0` or
-- `kind NOT IN (1, 7, 8)` in a literal, as every listing does
-- (`content::kind`).
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_listed_created`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_listed_created
    ON item (created) WHERE kind <> 8;
