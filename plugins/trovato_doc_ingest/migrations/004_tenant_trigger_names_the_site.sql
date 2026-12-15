-- The trigger function that stores each `doc_ingest_status` row's site, re-created
-- with its local variable named for what it holds. It behaves exactly as
-- before: only the name of the variable changes.
CREATE OR REPLACE FUNCTION doc_ingest_status_tenant() RETURNS trigger AS $$
DECLARE
    site UUID;
BEGIN
    SELECT i.tenant_id INTO site FROM item i WHERE i.id = NEW.item_id;
    NEW.tenant_id := COALESCE(site, '0193a5a0-0001-7000-8000-000000000001');
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
