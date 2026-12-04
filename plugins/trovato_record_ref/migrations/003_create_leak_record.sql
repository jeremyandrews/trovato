-- A lightweight-record backing table with columns the record type does not
-- declare.
--
-- `leak_record` in `trovato_record_ref.info.toml` maps `shown` (a column) and
-- `note` (a key of the `fields` document). The table also carries
-- `secret_column`, and the document carries `secret_key`; neither is in the
-- field map, so no gather over the record type may ever return them. A plugin
-- keeps private state beside what it exposes, and this table is the shape that
-- holds the kernel to returning only the declared part.
CREATE TABLE IF NOT EXISTS record_leak (
    id            UUID PRIMARY KEY,
    title         VARCHAR(255) NOT NULL,
    shown         TEXT,
    secret_column TEXT,
    fields        JSONB NOT NULL DEFAULT '{}'::jsonb,
    created       BIGINT NOT NULL,
    changed       BIGINT NOT NULL
);
