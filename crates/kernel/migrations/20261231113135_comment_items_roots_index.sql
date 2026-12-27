-- no-transaction
-- A host's top level comments, newest first (BG11 part 8): the newest first
-- read walks from one to the next without reading the replies between them.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_comment_roots
    ON item (host_id, thread DESC) WHERE kind = 1 AND strpos(thread, '.') = 0;
