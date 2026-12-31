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

-- The same two columns of the audit log, a plugin's table: here as well as in the
-- plugin's own migrations, so that this release can write its rows with a
-- plugins directory of the release before.
DO $$
BEGIN
    IF to_regclass('audit_log') IS NOT NULL THEN
        ALTER TABLE audit_log
            ADD COLUMN IF NOT EXISTS tenant_id UUID REFERENCES tenant (id) ON DELETE CASCADE,
            ADD COLUMN IF NOT EXISTS by_network BOOLEAN NOT NULL DEFAULT FALSE;
    END IF;
END
$$;

-- Who acted, for the rows of `audit_log` and `tool_invocation` marked
-- `by_network`, and all that the site's own row leaves out. `row_id` is the
-- row's id in either (both are version 7 UUIDs made for the row). `entity_id` is
-- the audited id, or the name of the tool as it was called; `details` the row's
-- whole `details` or `input`.
CREATE TABLE audit_network_actor (
    row_id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenant (id) ON DELETE CASCADE,
    user_id UUID,
    ip_address VARCHAR(45) NOT NULL DEFAULT '',
    entity_id VARCHAR(255) NOT NULL DEFAULT '',
    details JSONB NOT NULL DEFAULT '{}'::jsonb,
    credential_id UUID,
    oauth_client_id TEXT,
    proposal_id UUID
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
