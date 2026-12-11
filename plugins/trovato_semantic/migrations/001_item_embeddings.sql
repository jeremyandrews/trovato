-- The item embedding table, owned by this plugin.
--
-- A site that already has it (the kernel's historical migrations create it
-- where pgvector is installed) keeps it, rows and all: every statement here is
-- a no-op then. Where pgvector is not installed nothing is created, and the
-- plugin's admin screen says so.
DO $$
BEGIN
    BEGIN
        CREATE EXTENSION IF NOT EXISTS vector;
    EXCEPTION
        WHEN OTHERS THEN
            RAISE NOTICE 'pgvector extension not available; semantic search disabled';
    END;

    IF EXISTS (SELECT 1 FROM pg_type WHERE typname = 'vector') THEN
        CREATE TABLE IF NOT EXISTS item_embeddings (
            id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
            item_id     UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
            field_name  VARCHAR(128) NOT NULL,
            model       VARCHAR(128) NOT NULL,
            dimensions  INT NOT NULL,
            embedding   vector NOT NULL,
            created_at  BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM now())::BIGINT,
            tenant_id   UUID NOT NULL
                        DEFAULT '0193a5a0-0001-7000-8000-000000000001'
                        REFERENCES tenant(id) ON DELETE CASCADE,
            UNIQUE(item_id, field_name, model)
        );
        CREATE INDEX IF NOT EXISTS idx_item_embeddings_model
            ON item_embeddings(model);
        CREATE INDEX IF NOT EXISTS idx_item_embeddings_tenant_model
            ON item_embeddings (tenant_id, model);
    END IF;
END;
$$;
