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
-- Compatible: a new row and a nullable column with no default, which the
-- previous release never reads. The index is
-- 20261231003501_file_managed_media_id_index.sql, built concurrently.

INSERT INTO item_kind (name, code, searchable) VALUES ('media', 5, false)
ON CONFLICT (name) DO NOTHING;

ALTER TABLE file_managed
    ADD COLUMN media_id UUID REFERENCES item(id) ON DELETE SET NULL;
