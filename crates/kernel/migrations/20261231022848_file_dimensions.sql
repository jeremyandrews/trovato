-- An image's upright size in pixels (B478h), so a picture is drawn with a
-- real `width` and `height` and the page does not shift as it loads.
--
-- Expand only: two nullable columns the previous release never reads. A file
-- stored before this release has none until its first derivative is made,
-- when the image style route records them; a file that is not an image never
-- has them.
ALTER TABLE file_managed ADD COLUMN IF NOT EXISTS width INTEGER;
ALTER TABLE file_managed ADD COLUMN IF NOT EXISTS height INTEGER;

COMMENT ON COLUMN file_managed.width IS 'Upright image width in pixels (EXIF orientation applied); NULL when unknown or not an image';
COMMENT ON COLUMN file_managed.height IS 'Upright image height in pixels (EXIF orientation applied); NULL when unknown or not an image';
