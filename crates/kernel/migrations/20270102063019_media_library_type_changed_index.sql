-- no-transaction
-- The media library of one type, by its last change (BG15 part 7): one page is the
-- next 50 entries after the cursor, read in either direction.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_media_type_changed
    ON item (tenant_id, type, changed DESC, id DESC) WHERE kind = 5;
