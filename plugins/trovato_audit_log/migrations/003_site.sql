-- Each site has its own audit trail (BG57s26).
-- Forward-only migration; no rollback.
--
-- `tenant_id` is the site the row is of. It may be empty: the release before
-- this one goes on writing rows without it, and a row whose site is not known
-- for certain keeps none. Such a row is the operator's to read and nobody
-- else's, never the main site's own. A site's rows go with it.
--
-- `by_network` is a row a network administrator left on a site. It names
-- nobody; who it was is the kernel's `audit_network_actor`.
ALTER TABLE audit_log
    ADD COLUMN IF NOT EXISTS tenant_id UUID REFERENCES tenant (id) ON DELETE CASCADE,
    ADD COLUMN IF NOT EXISTS by_network BOOLEAN NOT NULL DEFAULT FALSE;
