-- Hosted tenancy part 6: an assistant conversation belongs to the blog it was
-- started on, and is listed and read there only.
--
-- Every existing row is the default tenant's, which is also where the column
-- default puts a row the previous release inserts. One open conversation per
-- person per thing becomes one per person per thing per blog: the same
-- administrator may configure the same scope on two blogs at once. The
-- previous release inserts without `ON CONFLICT` and only ever on the
-- default tenant, where the new index allows exactly what the old one did.
--
-- trovato:contract 0.105.0: `ai_conversation_open_uq` is named by no `ON CONFLICT` in this tree or the previous release, and its rule holds per blog under `ai_conversation_open_tenant_uq`
ALTER TABLE ai_conversation
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001'
    REFERENCES tenant(id) ON DELETE CASCADE;
CREATE UNIQUE INDEX IF NOT EXISTS ai_conversation_open_tenant_uq
    ON ai_conversation (tenant_id, user_id, scope, COALESCE(scope_id, ''))
    WHERE status = 'open';
DROP INDEX IF EXISTS ai_conversation_open_uq;
