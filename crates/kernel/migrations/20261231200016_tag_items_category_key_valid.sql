-- Validates the key of the previous file and the kind check of
-- `20261231182824_tag_items.sql` (BG11 part 12), in a transaction of its own,
-- so that the table is read under a lock that lets reads and writes through.
ALTER TABLE item VALIDATE CONSTRAINT item_category_id_fkey;
ALTER TABLE item VALIDATE CONSTRAINT item_category_of_kind;
