-- Hosted tenancy part 10: An ingest status is one blog's: it reports on an item, and takes the item's blog.
--
-- Existing rows take their item's blog; a row whose item is gone, and every
-- row of a single site, stays on the default tenant (the network's own), so a
-- single site install is unchanged. Whatever writes a row (this plugin, or the
-- kernel for the item it names), the trigger stores the item's blog, so no
-- writer has to know about blogs. On a blog's own host plugin SQL naming this
-- table is refused (`tenant_scope::PLUGIN_BLOG_TABLES`), as for the kernel's
-- per blog tables, until plugin storage is scoped by the host.
ALTER TABLE doc_ingest_status
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001';

UPDATE doc_ingest_status t
   SET tenant_id = i.tenant_id
  FROM item i
 WHERE i.id = t.item_id
   AND t.tenant_id <> i.tenant_id;

CREATE OR REPLACE FUNCTION doc_ingest_status_tenant() RETURNS trigger AS $$
DECLARE
    blog UUID;
BEGIN
    SELECT i.tenant_id INTO blog FROM item i WHERE i.id = NEW.item_id;
    NEW.tenant_id := COALESCE(blog, '0193a5a0-0001-7000-8000-000000000001');
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER doc_ingest_status_tenant
    BEFORE INSERT OR UPDATE ON doc_ingest_status
    FOR EACH ROW EXECUTE FUNCTION doc_ingest_status_tenant();
