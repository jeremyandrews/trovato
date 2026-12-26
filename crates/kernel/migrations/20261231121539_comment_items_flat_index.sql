-- no-transaction
-- A host's comments by date (BG11 part 8), for a thread shown flat, oldest or
-- newest first.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_comment_flat
    ON item (host_id, created, id) WHERE kind = 1;
