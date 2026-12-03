-- B441: an edit in a stage is a revision of the item, never a copy.
--
-- `item_revision.stage_id` records where a revision was made: NULL is Live,
-- a stage id is that stage. Revisions stay immutable (`item_revision_immutable`):
-- the column is written once, when the revision is inserted.
--
-- `stage_item_revision` is a stage's pending revision of an existing item:
-- one row per stage and item. `revision_id` is the revision the stage shows
-- and a publish makes current; `base_revision_id` is the item's current
-- revision when the stage first edited it, so a publish can tell whether
-- Live moved on since (a `live_modified` conflict, decided by revision ids).
-- A publish or a discard deletes the row; the revisions stay as history.
--
-- `staged_by` names who made the stage's first edit, with no foreign key, as
-- `stage_publish.user_id`: the record outlives the user it names.
--
-- Live reads never touch this table. A read in a stage joins it once by its
-- primary key (stage, item), and Live writes that check for a pending
-- revision of an item use the item index.
ALTER TABLE item_revision ADD COLUMN IF NOT EXISTS stage_id UUID;

CREATE TABLE IF NOT EXISTS stage_item_revision (
    stage_id UUID NOT NULL REFERENCES category_tag(id) ON DELETE CASCADE,
    item_id UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    revision_id UUID NOT NULL REFERENCES item_revision(id) ON DELETE CASCADE,
    base_revision_id UUID REFERENCES item_revision(id) ON DELETE SET NULL,
    staged_by UUID,
    staged_at BIGINT NOT NULL,
    PRIMARY KEY (stage_id, item_id)
);

CREATE INDEX IF NOT EXISTS stage_item_revision_item
    ON stage_item_revision (item_id);
CREATE INDEX IF NOT EXISTS stage_item_revision_revision
    ON stage_item_revision (revision_id);
CREATE INDEX IF NOT EXISTS stage_item_revision_base
    ON stage_item_revision (base_revision_id) WHERE base_revision_id IS NOT NULL;
