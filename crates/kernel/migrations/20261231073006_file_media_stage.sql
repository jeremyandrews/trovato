-- The stage a media item's file waits on (BG15 part 6a).
--
-- A stage revision of a media item may name a new file. Until the stage is
-- published that file is the stage's alone, so its row records the stage and
-- the file rule (`access::files`) serves it to that stage's readers and never
-- through the media item's uses on Live. NULL once the file is Live, as every
-- file is today; nothing sets it yet.
--
-- Additive and nullable: the previous release neither reads nor writes it. No
-- foreign key: the file of a stage that is gone stays shut to readers rather
-- than turning Live.
ALTER TABLE file_managed ADD COLUMN media_stage_id UUID;

COMMENT ON COLUMN file_managed.media_stage_id IS
    'The stage whose version of the media item names this file; NULL once Live.';
