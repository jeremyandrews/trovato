-- Hosted tenancy part 3: a redirect belongs to one blog. Existing rows stay on
-- the default tenant (the network's own), so a single site install is
-- unchanged.
--
-- A source and language now name one redirect per blog. Lookups took the
-- newest row of a duplicated pair (`ORDER BY created DESC LIMIT 1`), so the
-- older rows were never served and go before the constraint is added. Two
-- rows created in the same second had no defined order; of those, the one
-- with the highest id is kept, which may not be the one that was served. A constraint
-- rather than a bare index, so config import re-keys a row that collides.
--
-- trovato:contract 0.105.0: nothing in the previous release depends on a source being repeatable; a redirect written twice with one source and language is now refused instead of stored behind the newer one
ALTER TABLE redirect
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001';

DELETE FROM redirect
 WHERE id IN (
    SELECT id FROM (
        SELECT id, row_number() OVER (
                   PARTITION BY tenant_id, source, language
                   ORDER BY created DESC, id DESC) AS rank
          FROM redirect
    ) ranked
    WHERE rank > 1
 );

-- Since BG15w the kernel's own migration may have made the table, with this
-- constraint already on it; it is added only when it is not there.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conrelid = 'redirect'::regclass
           AND conname = 'uq_redirect_tenant_source_language'
    ) THEN
        ALTER TABLE redirect
            ADD CONSTRAINT uq_redirect_tenant_source_language
            UNIQUE (tenant_id, source, language);
    END IF;
END $$;
