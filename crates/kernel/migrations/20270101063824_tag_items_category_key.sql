-- A tag goes with its category (BG11 part 12), as a row of `category_tag`
-- does: the foreign key of `item.category_id`. After the index of
-- `20270101042810_tag_items_order_index.sql`, which its cascade reads, not with
-- the column. `NOT VALID` takes no scan under the lock; the next file
-- validates it.
-- trovato:contract 0.107.0: the previous release does not write `item.category_id`, so nothing it stores breaks the key, and names the constraint in no `ON CONFLICT`
ALTER TABLE item
    ADD CONSTRAINT item_category_id_fkey FOREIGN KEY (category_id) REFERENCES category(id)
    ON DELETE CASCADE NOT VALID;
