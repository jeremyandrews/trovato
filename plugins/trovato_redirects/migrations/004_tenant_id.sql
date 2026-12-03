-- Hosted tenancy part 3: a redirect belongs to one blog. Existing rows stay on
-- the default tenant (the network's own), so a single site install is
-- unchanged.
ALTER TABLE redirect
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001' REFERENCES tenant(id);

-- A source and language now name one redirect per blog. Lookups already took
-- the newest row of a duplicated pair (`ORDER BY created DESC LIMIT 1`), so
-- only the shadowed older rows go before the index is built.
DELETE FROM redirect r
 USING redirect newer
 WHERE newer.tenant_id = r.tenant_id
   AND newer.source = r.source
   AND newer.language = r.language
   AND (newer.created, newer.id) > (r.created, r.id);

CREATE UNIQUE INDEX IF NOT EXISTS uq_redirect_tenant_source_language
    ON redirect (tenant_id, source, language);
