-- no-transaction
-- BG66b: the index a fair claim finds the next blog with ready rows on. Built
-- concurrently; a failed build leaves an INVALID index under this name:
-- DROP INDEX CONCURRENTLY scheduled_timer_blog_due, then rerun.
CREATE INDEX CONCURRENTLY scheduled_timer_blog_due
    ON scheduled_timer ((COALESCE(tenant_id, '00000000-0000-0000-0000-000000000000'::uuid)),
                        (CASE WHEN status = 'running' THEN claimed_until ELSE run_at END))
    WHERE status IN ('scheduled', 'running');
