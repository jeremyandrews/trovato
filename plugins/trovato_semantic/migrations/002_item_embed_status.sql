-- The observable per item embedding state, owned by this plugin. A site that
-- already has the table keeps it.
CREATE TABLE IF NOT EXISTS item_embed_status (
    item_id      UUID PRIMARY KEY REFERENCES item(id) ON DELETE CASCADE,
    state        TEXT NOT NULL DEFAULT 'pending'
                 CHECK (state IN ('pending', 'indexed', 'failed')),
    model        VARCHAR(128),
    content_hash TEXT,
    embedded_at  BIGINT,
    last_error   TEXT,
    updated_at   BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM now())::BIGINT
);

CREATE INDEX IF NOT EXISTS idx_item_embed_status_state
    ON item_embed_status (state);
