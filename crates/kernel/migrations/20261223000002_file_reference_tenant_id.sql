-- Hosted tenancy part 3: a file reference belongs to the blog of its item.
-- Backfilled from the item, so every reference already stored keeps the blog
-- its item is on.
ALTER TABLE file_reference
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001' REFERENCES tenant(id);

UPDATE file_reference fr
   SET tenant_id = i.tenant_id
  FROM item i
 WHERE i.id = fr.item_id
   AND fr.tenant_id IS DISTINCT FROM i.tenant_id;

CREATE INDEX IF NOT EXISTS idx_file_reference_tenant_id ON file_reference (tenant_id);
