-- Hosted tenancy part 10: A translation is one blog's: it translates an item, and takes the item's blog.
--
-- Existing rows take their item's blog; a row whose item is gone, and every
-- row of a single site, stays on the default tenant (the network's own), so a
-- single site install is unchanged. Whatever writes a row (this plugin, or the
-- kernel for the item it names), the trigger stores the item's blog, so no
-- writer has to know about blogs, and the plugin's own SQL, which reads and
-- writes by item, works on a blog's host as before
-- (`tenant_scope::PLUGIN_BLOG_TABLES`).
--
-- Does nothing where `item_translation` is the kernel's view (001 says why).
DO $move$
BEGIN
    IF (SELECT relkind FROM pg_class WHERE oid = to_regclass('item_translation')) = 'v' THEN
        RETURN;
    END IF;

    ALTER TABLE item_translation
        ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
        DEFAULT '0193a5a0-0001-7000-8000-000000000001';

    UPDATE item_translation t
       SET tenant_id = i.tenant_id
      FROM item i
     WHERE i.id = t.item_id
       AND t.tenant_id <> i.tenant_id;

    CREATE OR REPLACE FUNCTION item_translation_tenant() RETURNS trigger AS $$
    DECLARE
        blog UUID;
    BEGIN
        SELECT i.tenant_id INTO blog FROM item i WHERE i.id = NEW.item_id;
        NEW.tenant_id := COALESCE(blog, '0193a5a0-0001-7000-8000-000000000001');
        RETURN NEW;
    END;
    $$ LANGUAGE plpgsql;

    CREATE OR REPLACE TRIGGER item_translation_tenant
        BEFORE INSERT OR UPDATE ON item_translation
        FOR EACH ROW EXECUTE FUNCTION item_translation_tenant();
END;
$move$;
