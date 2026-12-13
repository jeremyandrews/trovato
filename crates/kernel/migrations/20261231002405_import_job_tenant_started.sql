-- no-transaction
-- BG66b: the index a fair claim finds the next blog with ready rows on. Built
-- concurrently; a failed build leaves an INVALID index under this name:
-- DROP INDEX CONCURRENTLY import_job_tenant_started, then rerun.
CREATE INDEX CONCURRENTLY import_job_tenant_started
    ON import_job (tenant_id, started);
