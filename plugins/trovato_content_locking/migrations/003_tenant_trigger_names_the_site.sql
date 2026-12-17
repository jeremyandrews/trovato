-- The trigger function that stores each `editing_lock` row's site, re-created
-- with its local variable named for what it holds. It behaves exactly as
-- before: only the name of the variable changes.
CREATE OR REPLACE FUNCTION editing_lock_tenant() RETURNS trigger AS $$
DECLARE
    site UUID;
BEGIN
    IF TG_OP = 'UPDATE'
       AND NEW.entity_type = OLD.entity_type
       AND NEW.entity_id = OLD.entity_id THEN
        NEW.tenant_id := OLD.tenant_id;
        RETURN NEW;
    END IF;
    IF NEW.entity_type = 'item'
       AND NEW.entity_id ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' THEN
        SELECT i.tenant_id INTO site FROM item i WHERE i.id = NEW.entity_id::uuid;
    END IF;
    NEW.tenant_id := COALESCE(site, '0193a5a0-0001-7000-8000-000000000001');
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
