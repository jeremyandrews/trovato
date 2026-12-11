-- The target field a conversion was written to, so that a mapping pointed at
-- another field converts the same file again. Additive; NULL on older rows.
ALTER TABLE doc_ingest_status ADD COLUMN IF NOT EXISTS target_field VARCHAR(64);
