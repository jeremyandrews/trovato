-- Hosted tenancy part 10: A lock is one blog's: it locks an item, and takes the item's blog. A lock on anything else stays on the default tenant.
--
-- Existing rows take their item's blog; a row whose item is gone, and every
-- row of a single site, stays on the default tenant (the network's own), so a
-- single site install is unchanged. Whatever writes a row (this plugin, or the
-- kernel for the item it names), the trigger stores the item's blog, so no
-- writer has to know about blogs (`tenant_scope::PLUGIN_BLOG_TABLES`).
--
-- `entity_id` is text, so the item is found by the id cast to a UUID, which
-- the item's primary key answers, and only when the text is a UUID. A renewal
-- that leaves the locked entity alone keeps the row's blog without a lookup.
ALTER TABLE editing_lock
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001';

UPDATE editing_lock t
   SET tenant_id = i.tenant_id
  FROM item i
 WHERE t.entity_type = 'item'
   AND i.id = CASE
       WHEN t.entity_id ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
       THEN t.entity_id::uuid
   END
   AND t.tenant_id <> i.tenant_id;

CREATE OR REPLACE FUNCTION editing_lock_tenant() RETURNS trigger AS $$
DECLARE
    blog UUID;
BEGIN
    IF TG_OP = 'UPDATE'
       AND NEW.entity_type = OLD.entity_type
       AND NEW.entity_id = OLD.entity_id THEN
        NEW.tenant_id := OLD.tenant_id;
        RETURN NEW;
    END IF;
    IF NEW.entity_type = 'item'
       AND NEW.entity_id ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' THEN
        SELECT i.tenant_id INTO blog FROM item i WHERE i.id = NEW.entity_id::uuid;
    END IF;
    NEW.tenant_id := COALESCE(blog, '0193a5a0-0001-7000-8000-000000000001');
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER editing_lock_tenant
    BEFORE INSERT OR UPDATE ON editing_lock
    FOR EACH ROW EXECUTE FUNCTION editing_lock_tenant();
