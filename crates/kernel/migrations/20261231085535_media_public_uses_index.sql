-- no-transaction
-- Whether a media item has a public use, and how many, in one probe (BG15 part
-- 6b): the rows marked `item_reference.public_use`. Built without blocking
-- writes, alone in its file.
CREATE INDEX CONCURRENTLY IF NOT EXISTS item_reference_public_use
    ON item_reference (target_id) WHERE public_use;
