-- no-transaction
-- A site's audit rows, newest first (BG57s26): the report's pages from either
-- end, and the rows that go with a deleted site.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `audit_log`.
CREATE INDEX CONCURRENTLY idx_audit_log_site
    ON audit_log (tenant_id, created DESC, id DESC);
