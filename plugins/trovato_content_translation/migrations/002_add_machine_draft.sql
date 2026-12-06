-- B319: whether a translation started from a machine draft an editor then
-- reviewed and saved. Expand only: the previous release neither reads nor
-- writes the column, and the default keeps its inserts valid.

ALTER TABLE item_translation
    ADD COLUMN IF NOT EXISTS machine_draft BOOLEAN NOT NULL DEFAULT FALSE;
