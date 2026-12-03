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
-- The stage reference is RESTRICT, as an item's is: a stage holding a
-- pending revision is not deleted, so an edit never goes with it unseen.
--
-- `staged_by` names who made the stage's first edit, with no foreign key, as
-- `stage_publish.user_id`: the record outlives the user it names.
--
-- Live reads never touch this table. A read in a stage joins it once by its
-- primary key (stage, item), and Live writes that check for a pending
-- revision of an item use the item index.
ALTER TABLE item_revision ADD COLUMN IF NOT EXISTS stage_id UUID;

CREATE TABLE IF NOT EXISTS stage_item_revision (
    stage_id UUID NOT NULL REFERENCES category_tag(id) ON DELETE RESTRICT,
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

-- `stage_published_revision` names each stage revision a publish made
-- current, and when. Such a revision is Live history from then on: the
-- revision list shows it, and "the latest revision" orders it by when it was
-- published, not by when the stage wrote it, so an older Live revision is
-- never taken for a draft ahead of it. Revisions are immutable, so the fact
-- is kept beside them rather than by clearing their `stage_id`.
-- `published_at` is in seconds, as `item_revision.created` is; within one
-- second, `publish_order` (a time ordered id taken at the publish) orders the
-- revision against Live revision ids, so a Live save made in the same second
-- just before the publish is never taken for the later one.
CREATE TABLE IF NOT EXISTS stage_published_revision (
    revision_id UUID PRIMARY KEY REFERENCES item_revision(id) ON DELETE CASCADE,
    item_id UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    published_at BIGINT NOT NULL,
    publish_order UUID NOT NULL
);

CREATE INDEX IF NOT EXISTS stage_published_revision_item
    ON stage_published_revision (item_id);
