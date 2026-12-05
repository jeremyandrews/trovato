-- Hosted tenancy part 6: search statistics are counted per blog.
--
-- Each daily count row names the blog its searches were made on. Every row
-- already stored is the default tenant's, which is where a single site's
-- counts keep going. The keys widen to name the blog, so two blogs counting
-- the same query on the same day add to two rows, not one.
--
-- trovato:contract 0.105.0: the keys `search_query_daily (day, query)` and `search_daily (day)` are no longer named by this tree, whose analytics flush names `(tenant_id, day, query)` and `(tenant_id, day)`; the previous release's flush still names the old keys as its `ON CONFLICT` arbiters and would fail, so this file is `_incompatible_`
ALTER TABLE search_query_daily
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001'
    REFERENCES tenant(id) ON DELETE CASCADE;
ALTER TABLE search_query_daily DROP CONSTRAINT search_query_daily_pkey;
ALTER TABLE search_query_daily ADD PRIMARY KEY (tenant_id, day, query);

ALTER TABLE search_daily
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001'
    REFERENCES tenant(id) ON DELETE CASCADE;
ALTER TABLE search_daily DROP CONSTRAINT search_daily_pkey;
ALTER TABLE search_daily ADD PRIMARY KEY (tenant_id, day);

-- The nightly prune deletes by day across every blog.
CREATE INDEX IF NOT EXISTS search_query_daily_day_idx ON search_query_daily (day);
