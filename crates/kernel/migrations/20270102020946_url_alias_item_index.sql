-- no-transaction
-- BG15x: an item's addresses by language and stage, read by every item
-- save, publish and discard that writes them, and by the claims' release.
-- Built concurrently; a failed build leaves an INVALID index under this
-- name: DROP INDEX CONCURRENTLY url_alias_item_language_stage, then rerun.
CREATE INDEX CONCURRENTLY url_alias_item_language_stage
    ON url_alias (item_id, language, stage_id);
