-- BG54a fixture: a unique key that carries a payload column in INCLUDE.
-- The key is `code` alone; the kernel widens it to (tenant_id, code) and keeps
-- the INCLUDE, and a structured upsert on `code` finds the widened key.
ALTER TABLE bg54_note ADD COLUMN IF NOT EXISTS code TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS bg54_note_code_uq ON bg54_note (code) INCLUDE (hits);
