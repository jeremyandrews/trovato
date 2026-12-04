-- Hosted tenancy part 3: a file reference belongs to the blog of its item.
-- Backfilled from the item, so every reference already stored keeps the blog
-- its item is on. No index: references are read by file or by item.
ALTER TABLE file_reference
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001';

UPDATE file_reference fr
   SET tenant_id = i.tenant_id
  FROM item i
 WHERE i.id = fr.item_id
   AND fr.tenant_id IS DISTINCT FROM i.tenant_id;

-- A reference from an item to a file of another blog was never meant to be
-- stored (a write now skips such a file as one that does not exist); one
-- written before this release would let that item vouch for the file in the
-- other blog's media listing, so it goes.
DELETE FROM file_reference fr
 USING file_managed f
 WHERE f.id = fr.file_id
   AND f.tenant_id <> fr.tenant_id;
