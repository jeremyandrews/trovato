-- no-transaction
-- The media library of one author, newest or oldest first (BG15 part 8): the
-- "mine" filter, and another author's media by age. One page is the next 50
-- entries after the cursor, read in either direction.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. Compatible: the previous release never reads it.
CREATE INDEX CONCURRENTLY idx_item_media_author_created
    ON item (tenant_id, author_id, created DESC, id DESC) WHERE kind = 5;
