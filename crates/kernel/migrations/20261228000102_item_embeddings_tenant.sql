-- Hosted tenancy part 6: an item embedding names its item's blog, so a
-- similarity search on one blog never ranks another blog's items.
--
-- `item_embeddings` exists only where pgvector is installed (migration
-- 20260402000001), so everything here runs only when the table is there.
-- Existing rows take their item's blog; the column default (the default
-- tenant) is what a row the previous release inserts gets, as every row did
-- before. The composite index serves the similarity search's filter.
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM information_schema.tables
        WHERE table_schema = current_schema() AND table_name = 'item_embeddings'
    ) THEN
        ALTER TABLE item_embeddings
            ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
            DEFAULT '0193a5a0-0001-7000-8000-000000000001'
            REFERENCES tenant(id) ON DELETE CASCADE;
        UPDATE item_embeddings e
            SET tenant_id = i.tenant_id
            FROM item i
            WHERE i.id = e.item_id AND i.tenant_id <> e.tenant_id;
        CREATE INDEX IF NOT EXISTS idx_item_embeddings_tenant_model
            ON item_embeddings (tenant_id, model);
    END IF;
END;
$$;
