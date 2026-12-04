-- no-transaction
-- B441: the newest revision an item made on Live, read by "the latest
-- revision" (a moderated save, the moderation dashboard) without visiting
-- the item's stage revisions, however many a stage left unpublished. Built
-- concurrently; a failed build leaves an INVALID index under this name:
-- DROP INDEX CONCURRENTLY item_revision_live_latest, then rerun.
CREATE INDEX CONCURRENTLY item_revision_live_latest ON item_revision (item_id, created DESC, id DESC) WHERE stage_id IS NULL;
