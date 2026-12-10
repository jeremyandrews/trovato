-- trovato:contract 0.106.0: nothing wrote webhook_delivery before this release, so no earlier code depends on its column types, defaults, foreign key or index
-- Delivery outcome columns, and a delivery table the plugin can write.
-- Forward-only migration; no rollback.
--
-- `status` is `retrying`, `sent` or `failed`; `duration_ms` is how long the
-- last attempt took. Rows written before this migration have neither.
--
-- The plugin writes through the structured `db` host calls, which bind every
-- string as `text`. Postgres will not store a `text` parameter in a `uuid` or
-- `jsonb` column, so the three columns the plugin writes from a string
-- (`id`, `webhook_id`, `payload`) become `text`, holding the same values.
-- Nothing wrote this table before this migration, so no row is converted in
-- practice. The foreign key goes with the type: a `text` column cannot
-- reference the `uuid` primary key of `webhook`, so the plugin's retention
-- (30 days) is what removes the rows of a deleted endpoint.
ALTER TABLE webhook_delivery DROP CONSTRAINT IF EXISTS webhook_delivery_webhook_id_fkey;

ALTER TABLE webhook_delivery ALTER COLUMN id DROP DEFAULT;
ALTER TABLE webhook_delivery ALTER COLUMN id TYPE TEXT USING id::text;
ALTER TABLE webhook_delivery ALTER COLUMN id SET DEFAULT gen_random_uuid()::text;

ALTER TABLE webhook_delivery ALTER COLUMN webhook_id TYPE TEXT USING webhook_id::text;

ALTER TABLE webhook_delivery ALTER COLUMN payload DROP DEFAULT;
ALTER TABLE webhook_delivery ALTER COLUMN payload TYPE TEXT USING payload::text;
ALTER TABLE webhook_delivery ALTER COLUMN payload SET DEFAULT '{}';

ALTER TABLE webhook_delivery ADD COLUMN IF NOT EXISTS status VARCHAR(16);
ALTER TABLE webhook_delivery ADD COLUMN IF NOT EXISTS duration_ms INTEGER;

CREATE INDEX IF NOT EXISTS idx_webhook_delivery_created ON webhook_delivery (created);
