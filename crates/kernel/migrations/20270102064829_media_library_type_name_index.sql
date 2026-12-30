-- no-transaction
-- The media library of one type, by name (BG15 part 7): one page is the
-- next 50 entries after the cursor, read in either direction.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_media_type_name
    ON item (tenant_id, type, lower(title), id) WHERE kind = 5;
