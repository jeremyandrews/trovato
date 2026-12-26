-- A comment goes with its host (BG11 part 8): the foreign key of
-- `item.host_id`. After the index of
-- `20261231103255_comment_items_thread_index.sql`, not with the column: until
-- that index is built, every item delete would read the whole of `item` for
-- the cascade. `NOT VALID` takes no scan under the lock; the next file
-- validates it.
-- trovato:contract 0.107.0: the previous release does not write `host_id`, so nothing it stores breaks the key, and names the constraint in no `ON CONFLICT`
ALTER TABLE item
    ADD CONSTRAINT item_host_id_fkey FOREIGN KEY (host_id) REFERENCES item(id)
    ON DELETE CASCADE NOT VALID;
