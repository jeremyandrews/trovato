-- no-transaction
-- Content by date, newest first (BG167): what a listing of content reads, with
-- no translation, comment or tag in between.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_content_created`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_content_created
    ON item (created DESC, id DESC) WHERE kind = 0;
