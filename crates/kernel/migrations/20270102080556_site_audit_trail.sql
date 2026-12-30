-- Each site has its own audit trail (BG57s26). `audit_log`'s own column is in
-- its plugin's migrations; this is the kernel's part.
--
-- `tenant_id` is the site a row is of. Empty in every row written before this
-- release and by the release before it, which goes on writing during a deploy:
-- such a row is the operator's to read and nobody else's, until the cron task
-- `audit_rows_placed` finds its site for certain. A site's rows go with it.
--
-- `by_network` is a row a network administrator left on a site. The row itself
-- names nobody: who it was, from where, and what the change's own words said
-- of them is in `audit_network_actor`, which the operator alone reads. So no
-- reader of a site's rows, a plugin's SQL included, can learn it.
ALTER TABLE tool_invocation
    ADD COLUMN tenant_id UUID REFERENCES tenant (id) ON DELETE CASCADE,
    ADD COLUMN by_network BOOLEAN NOT NULL DEFAULT FALSE;

-- The site of the account that was erased. No foreign key: the entry outlives
-- the site, and is loaded into a restored database that may not hold it. Empty
-- in older entries, which a replay erases all the same. IF NOT EXISTS because
-- restoring a site adds the column before it loads a newer ledger.
ALTER TABLE erased_account ADD COLUMN IF NOT EXISTS tenant_id UUID;

-- Who acted, for the rows of `audit_log` and `tool_invocation` marked
-- `by_network`. `row_id` is the row's id in either (both are version 7 UUIDs
-- made for the row). `details` is the row's `details` or `input` as it was
-- before the person was taken out of it.
CREATE TABLE audit_network_actor (
    row_id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenant (id) ON DELETE CASCADE,
    user_id UUID,
    ip_address VARCHAR(45) NOT NULL DEFAULT '',
    entity_id VARCHAR(255) NOT NULL DEFAULT '',
    details JSONB NOT NULL DEFAULT '{}'::jsonb
);
CREATE INDEX idx_audit_network_actor_site ON audit_network_actor (tenant_id);
CREATE INDEX idx_audit_network_actor_user ON audit_network_actor (user_id);

-- How far the task that finds the site of older rows has read each table: the
-- last row it looked at, by time and id.
CREATE TABLE audit_placing (
    name TEXT PRIMARY KEY,
    created BIGINT NOT NULL,
    row_id UUID NOT NULL
);

-- Whether `words` holds any of `person` (a name, an address, an id, an IP
-- address) as whole words, whatever the case. What has no letter or digit is
-- looked for as it is.
CREATE FUNCTION audit_names_person(words TEXT, person TEXT[]) RETURNS BOOLEAN
LANGUAGE sql IMMUTABLE AS $$
    SELECT EXISTS (
        SELECT 1
        FROM unnest(person) AS p (given),
             LATERAL (SELECT btrim(regexp_replace(lower(given), '[^[:alnum:]]+', ' ', 'g')) AS plain) q
        WHERE given <> ''
          AND CASE WHEN q.plain = '' THEN strpos(words, given) > 0
                   ELSE strpos(' ' || regexp_replace(lower(words), '[^[:alnum:]]+', ' ', 'g') || ' ',
                               ' ' || q.plain || ' ') > 0 END
    )
$$;

-- `details` with every value that names `person` replaced, at the top level:
-- a value is kept whole or not at all. A key that names them goes with it.
CREATE FUNCTION audit_without_person(details JSONB, person TEXT[]) RETURNS JSONB
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN jsonb_typeof(details) = 'object' THEN COALESCE((
            SELECT jsonb_object_agg(e.key,
                       CASE WHEN audit_names_person(e.value::text, person)
                            THEN to_jsonb('Network administrator'::text) ELSE e.value END)
            FROM jsonb_each(details) AS e (key, value)
            WHERE NOT audit_names_person(e.key, person)), '{}'::jsonb)
        WHEN audit_names_person(details::text, person) THEN '{}'::jsonb
        ELSE details
    END
$$;
