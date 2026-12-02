-- Hosted tenancy part 2: category_tag_hierarchy carries the blog its tag
-- belongs to, the same way 20260330000007 gave the other content tables
-- theirs. Existing rows stay on the default tenant (every tag written before
-- this part is the default tenant's), and the default keeps an insert that
-- names no tenant working, as for the other tables.
ALTER TABLE category_tag_hierarchy ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '0193a5a0-0001-7000-8000-000000000001' REFERENCES tenant(id);
CREATE INDEX IF NOT EXISTS idx_category_tag_hierarchy_tenant_id ON category_tag_hierarchy(tenant_id);
