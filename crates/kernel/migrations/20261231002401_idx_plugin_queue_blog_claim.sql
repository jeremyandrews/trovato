-- no-transaction
-- BG66b: the index a fair claim finds the next blog with ready rows on. Built
-- concurrently; a failed build leaves an INVALID index under this name:
-- DROP INDEX CONCURRENTLY idx_plugin_queue_blog_claim, then rerun.
CREATE INDEX CONCURRENTLY idx_plugin_queue_blog_claim
    ON plugin_queue (plugin_name, queue_name,
                     (COALESCE(tenant_id, '00000000-0000-0000-0000-000000000000'::uuid)),
                     priority DESC, created_at)
    WHERE status IN ('ready', 'claimed');
