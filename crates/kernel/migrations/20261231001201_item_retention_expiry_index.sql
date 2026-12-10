-- no-transaction
-- Retention is enforced by cron: an item is deleted `retention_days` after its
-- `created` time. This partial index holds only items that opted in, so a site
-- that sets none carries an empty index and the task reads nothing. Built
-- concurrently; a failed build leaves an INVALID index under this name:
-- DROP INDEX CONCURRENTLY item_retention_expiry, then rerun.
CREATE INDEX CONCURRENTLY item_retention_expiry
    ON item ((created + retention_days::bigint * 86400))
    WHERE retention_days IS NOT NULL;
