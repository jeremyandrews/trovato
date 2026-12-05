-- Hosted tenancy part 5: a gather a blog adds is that blog's own.
--
-- NULL is a shared gather, what every gather was before, so every existing
-- row (and every row an older binary still writes during a rolling deploy)
-- stays shared: served on every blog, each listing its own content. A gather
-- saved on a blog's own host stores the blog, and is served, routed and fed
-- there only. Deleting a blog deletes its own gathers.
ALTER TABLE gather_query
    ADD COLUMN IF NOT EXISTS tenant_id UUID NULL
    REFERENCES tenant(id) ON DELETE CASCADE;

CREATE INDEX IF NOT EXISTS idx_gather_query_tenant_id
    ON gather_query (tenant_id) WHERE tenant_id IS NOT NULL;
