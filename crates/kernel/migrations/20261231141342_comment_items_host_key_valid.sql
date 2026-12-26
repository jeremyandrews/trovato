-- Validates the key of the previous file (BG11 part 8), in a transaction of
-- its own, so that the table is read under a lock that lets reads and writes
-- through.
ALTER TABLE item VALIDATE CONSTRAINT item_host_id_fkey;
