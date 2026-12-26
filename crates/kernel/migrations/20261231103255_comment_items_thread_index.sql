-- no-transaction
-- A host's comments in thread order (BG11 part 8): a page of a thread is one
-- range of this index, whatever the thread's size, and so are a comment's
-- replies and the host's greatest key.
--
-- Partial on `host_id IS NOT NULL`, which only a comment has, rather than on
-- `kind = 1`: the foreign key's cascade asks for `host_id = $1` alone, which
-- implies the first and not the second, and without an index it would read the
-- whole of `item` on every item delete.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_comment_thread
    ON item (host_id, thread) WHERE host_id IS NOT NULL;
