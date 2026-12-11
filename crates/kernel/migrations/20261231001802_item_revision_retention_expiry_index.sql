-- no-transaction
-- The same for revisions: a past revision is deleted `retention_days` after it
-- was made. Built concurrently; a failed build leaves an INVALID index under
-- this name: DROP INDEX CONCURRENTLY item_revision_retention_expiry, then rerun.
CREATE INDEX CONCURRENTLY item_revision_retention_expiry
    ON item_revision ((created + retention_days::bigint * 86400))
    WHERE retention_days IS NOT NULL;
