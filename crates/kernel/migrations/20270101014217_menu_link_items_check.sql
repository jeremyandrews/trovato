-- Validates the check of `20270101002830_menu_link_items.sql` (BG15 part 18),
-- in a transaction of its own, so that the table is read under a lock that
-- lets reads and writes through. No row breaks it: every one is of another
-- kind and has no menu.
ALTER TABLE item VALIDATE CONSTRAINT item_menu_of_kind;
