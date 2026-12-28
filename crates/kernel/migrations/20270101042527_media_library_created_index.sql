-- no-transaction
-- The media library by age, newest or oldest first (BG15 part 7): one page is the
-- next 50 entries after the cursor, read in either direction.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_media_created
    ON item (tenant_id, created DESC, id DESC) WHERE kind = 5;
