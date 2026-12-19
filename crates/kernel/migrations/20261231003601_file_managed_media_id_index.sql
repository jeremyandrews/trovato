-- no-transaction
-- The files a media item owns (BG15 part 2a): the lookup from a media item to
-- its files, and the one `ON DELETE SET NULL` of `file_managed.media_id`
-- runs when a media item is deleted.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `file_managed`. It sorts after
-- `20261231003600_media_kind.sql`, which adds the column.
CREATE INDEX CONCURRENTLY idx_file_managed_media_id
    ON file_managed (media_id) WHERE media_id IS NOT NULL;
