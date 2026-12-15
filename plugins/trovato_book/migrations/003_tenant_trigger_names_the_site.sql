-- The trigger function that stores each `book_page` row's site, re-created
-- with its local variable named for what it holds. It behaves exactly as
-- before: only the name of the variable changes.
CREATE OR REPLACE FUNCTION book_page_tenant() RETURNS trigger AS $$
DECLARE
    site UUID;
BEGIN
    SELECT i.tenant_id INTO site FROM item i WHERE i.id = NEW.item_id;
    NEW.tenant_id := COALESCE(site, '0193a5a0-0001-7000-8000-000000000001');
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
