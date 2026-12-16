-- no-transaction
-- Seek directly to a site's next item id, including unpublished items on
-- every stage. If the build fails, drop the invalid index concurrently
-- before retrying.
CREATE INDEX CONCURRENTLY idx_item_site_page ON item (tenant_id, id);
