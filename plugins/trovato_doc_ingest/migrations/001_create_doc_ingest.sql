-- Document ingest: which File field of a content type feeds which long text
-- field, and where each conversion stands.
-- Forward-only and additive; no kernel table is touched.

CREATE TABLE IF NOT EXISTS doc_ingest_mapping (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    item_type VARCHAR(32) NOT NULL,
    source_field VARCHAR(64) NOT NULL,
    target_field VARCHAR(64) NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint,
    CONSTRAINT uq_doc_ingest_mapping UNIQUE (item_type, source_field)
);

-- One row per item and source field: the file it was last asked to convert and
-- the outcome. `status` is queued, converted or failed.
CREATE TABLE IF NOT EXISTS doc_ingest_status (
    item_id UUID NOT NULL,
    source_field VARCHAR(64) NOT NULL,
    file_id UUID NOT NULL,
    status VARCHAR(16) NOT NULL,
    words INTEGER,
    warnings INTEGER NOT NULL DEFAULT 0,
    reason TEXT,
    changed BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint,
    PRIMARY KEY (item_id, source_field)
);
