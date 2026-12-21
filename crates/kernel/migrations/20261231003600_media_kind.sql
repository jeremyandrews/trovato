-- Media are items (BG15 part 2a).
--
-- The kind `media` is one row of the `item_kind` registry
-- (20261231003300_item_kinds.sql): code 5, not searchable. Nothing else in
-- SQL changes for it; the triggers and `item_search_vector` read the row.
--
-- A file names the media item that owns it, `file_managed.media_id`: a file
-- belongs to at most one media item, and the media item of a `File` value is
-- one lookup by the file's id. The column is on the file, not the item,
-- because a media item's source field is revisioned: a new file uploaded for
-- a new revision is a new `file_managed` row owned by the same item, and the
-- earlier file keeps its owner. Deleting the media item leaves the file
-- unowned (`ON DELETE SET NULL`).
--
-- Compatible: a new row, a nullable column with no default, which the
-- previous release never reads, and a trigger that only acts on a file a
-- media item owns. The index is
-- 20261231003601_file_managed_media_id_index.sql, built concurrently.

INSERT INTO item_kind (name, code, searchable) VALUES ('media', 5, false)
ON CONFLICT (name) DO NOTHING;

ALTER TABLE file_managed
    ADD COLUMN media_id UUID REFERENCES item(id) ON DELETE SET NULL;

-- A file's deletion takes the media item made for it and never touched
-- since: one whose current source field holds the file, that is unpublished,
-- and that has at most the one revision it was made with. That item is the
-- record of an attachment, with nothing of anyone's own in it, and nothing
-- left to be once its file is gone. Any other media item is kept, its file
-- gone: one someone published or edited is theirs to delete, through the
-- item's own delete and its access check, and one whose source was replaced
-- in a later revision holds a newer file.
CREATE OR REPLACE FUNCTION file_managed_delete_media() RETURNS trigger AS $$
BEGIN
    IF OLD.media_id IS NOT NULL THEN
        DELETE FROM item i USING item_type t
        WHERE i.id = OLD.media_id
          AND t.type = i.type
          AND i.status = 0
          AND i.fields ->> (t.settings -> 'media' ->> 'source_field') = OLD.id::text
          AND (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) <= 1;
    END IF;
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER file_managed_delete_media
    AFTER DELETE ON file_managed
    FOR EACH ROW EXECUTE FUNCTION file_managed_delete_media();
