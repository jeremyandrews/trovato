-- BG54a fixture: a table whose unique key carries a payload column in
-- INCLUDE. The key is `code` alone; the kernel widens it to (tenant_id, code)
-- and keeps the INCLUDE, and a structured upsert on `code` finds the widened
-- key.
CREATE TABLE IF NOT EXISTS bg54_coded (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    code TEXT NOT NULL,
    run TEXT NOT NULL DEFAULT '',
    hits BIGINT NOT NULL DEFAULT 0
);

CREATE UNIQUE INDEX IF NOT EXISTS bg54_coded_code_uq ON bg54_coded (code) INCLUDE (hits);
