-- Hosted tenancy part 6: a proposal (a write an assistant conversation or a
-- tool call asked for and nobody has applied yet) belongs to the blog it was
-- made on, and is listed, read and decided there only.
--
-- Every existing row is the default tenant's, which is also where the column
-- default puts a row the previous release inserts.
ALTER TABLE tool_proposal
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001'
    REFERENCES tenant(id) ON DELETE CASCADE;
