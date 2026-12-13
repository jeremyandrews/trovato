-- no-transaction
-- BG66b: the index a plugin's per blog timer count reads, so a registration
-- visits only the registering blog's timers. Built concurrently; a failed build
-- leaves an INVALID index under this name:
-- DROP INDEX CONCURRENTLY scheduled_timer_owner_blog, then rerun.
CREATE INDEX CONCURRENTLY IF NOT EXISTS scheduled_timer_owner_blog
    ON scheduled_timer (owner, (COALESCE(tenant_id, '00000000-0000-0000-0000-000000000000'::uuid)));
