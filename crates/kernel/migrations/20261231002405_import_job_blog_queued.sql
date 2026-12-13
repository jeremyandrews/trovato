-- no-transaction
-- BG66b: the index a fair import claim finds the next blog's oldest queued job
-- on. Built concurrently; a failed build leaves an INVALID index under this
-- name: DROP INDEX CONCURRENTLY import_job_blog_queued, then rerun.
CREATE INDEX CONCURRENTLY IF NOT EXISTS import_job_blog_queued
    ON import_job (tenant_id, created, id) WHERE state = 'queued';
