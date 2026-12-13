-- no-transaction
-- BG66b: the index a fair claim finds the next blog with ready rows on. Built
-- concurrently; a failed build leaves an INVALID index under this name:
-- DROP INDEX CONCURRENTLY mail_outbox_blog_due, then rerun.
CREATE INDEX CONCURRENTLY mail_outbox_blog_due
    ON mail_outbox (tenant_id, priority, next_attempt_at, id)
    WHERE status IN ('queued', 'sending');
