-- no-transaction
-- The words of the media items (BG15 part 7), apart from the content's: what a
-- word finds in the media library without walking a sort.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_media_words
    ON item USING GIN (search_vector) WHERE kind = 5;
