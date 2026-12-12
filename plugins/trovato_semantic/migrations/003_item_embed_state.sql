-- The embedding state of each item, keyed by the item's id as text, owned by
-- this plugin.
--
-- It replaces `item_embed_status` for the plugin's own bookkeeping: the
-- structured `db` host calls bind every id as text and so cannot write or
-- match a `uuid` column, which the old table's key is. The key here is text
-- and has no foreign key; the plugin removes a row when its item is deleted.
-- An item's state in the old table is copied once, so a site that already
-- embedded its items does not embed them again. Created only where pgvector
-- is installed, like the tables before it.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_type WHERE typname = 'vector') THEN
        CREATE TABLE IF NOT EXISTS item_embed_state (
            item_key     TEXT PRIMARY KEY,
            state        TEXT NOT NULL DEFAULT 'pending'
                         CHECK (state IN ('pending', 'indexed', 'failed')),
            model        VARCHAR(128),
            content_hash TEXT,
            embedded_at  BIGINT,
            last_error   TEXT,
            updated_at   BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM now())::BIGINT
        );
        CREATE INDEX IF NOT EXISTS idx_item_embed_state_state
            ON item_embed_state (state);
        IF to_regclass('item_embed_status') IS NOT NULL THEN
            INSERT INTO item_embed_state
                (item_key, state, model, content_hash, embedded_at, last_error, updated_at)
            SELECT item_id::text, state, model, content_hash, embedded_at, last_error, updated_at
            FROM item_embed_status
            ON CONFLICT (item_key) DO NOTHING;
        END IF;
    END IF;
END;
$$;
