-- The uses of a media item a visitor may see (BG15 part 6b).
--
-- `public_use` is true on a row whose source is content that is published, on
-- Live, in no group and no group itself, and whose value holds the media
-- item's file rather than the media item's own name. The count of those rows
-- is the aggregate `media_public_uses` (`aggregate::media_uses`): each write
-- that sets or clears the mark moves the count by one in its own transaction,
-- so a write says what it changed and a second one changes nothing.
--
-- Additive: the previous release neither reads nor writes the column, and a
-- mark it leaves behind opens nothing (the file rule also reads the source's
-- status and stage). Every row starts unmarked, which only means the file is
-- decided from its uses, as before; `trovato aggregates rebuild
-- media_public_uses` marks and counts the rows already stored.
ALTER TABLE item_reference ADD COLUMN public_use BOOLEAN NOT NULL DEFAULT FALSE;

COMMENT ON COLUMN item_reference.public_use IS
    'The source shows the target media item''s file to every visitor; counted in item_aggregate as media_public_uses.';
