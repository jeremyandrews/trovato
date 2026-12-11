-- BG15b: the item reference index.
--
-- `item_reference` holds one row per item that references another item: the
-- target, the source, the source's field that names it, and the stage whose
-- values hold the reference (the Live stage's id for the Live row's values,
-- else the stage of the row or of the open stage revision). It is a lookup
-- index, rebuildable from the items' fields (`trovato references rebuild`),
-- never a second source of truth.
--
-- Rows are written in each item write's own transaction by
-- `content::item_write::apply_row_effects`. `source_live_published` is the
-- index's own copy of "the source is Live and published", for one hot query
-- later (file serving); the trigger below keeps it when the source's status
-- changes, whatever statement changes it. Either side's delete takes its
-- rows.
--
-- No row names its own source, nor an id that is not an item of the
-- source's blog; `tenant_id` is the source's blog.
--
-- A new table, empty, with its indexes built here: compatible with the
-- previous release, which never reads it. The rows of items already stored
-- are written by `trovato references rebuild`, run once after the upgrade.
CREATE TABLE IF NOT EXISTS item_reference (
    target_id             UUID        NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    source_id             UUID        NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    field                 VARCHAR(64) NOT NULL,
    stage_id              UUID        NOT NULL,
    source_live_published BOOLEAN     NOT NULL,
    tenant_id             UUID        NOT NULL,
    PRIMARY KEY (target_id, source_id, field, stage_id)
);

-- The rows of one source: what a write of it reads and rewrites, and what
-- the source's delete cascades through.
CREATE INDEX IF NOT EXISTS item_reference_source ON item_reference (source_id);

-- Whether a published Live item uses a target: one probe.
CREATE INDEX IF NOT EXISTS item_reference_published ON item_reference (target_id)
    WHERE source_live_published;

-- A source's status change sets the flag on its Live rows, in the statement's
-- own transaction. Only an update that changes `status` fires it.
CREATE OR REPLACE FUNCTION item_reference_published_sync() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE item_reference
       SET source_live_published =
           (NEW.stage_id = '0193a5a0-0000-7000-8000-000000000001' AND NEW.status = 1)
     WHERE source_id = NEW.id
       AND stage_id = '0193a5a0-0000-7000-8000-000000000001'
       AND source_live_published IS DISTINCT FROM
           (NEW.stage_id = '0193a5a0-0000-7000-8000-000000000001' AND NEW.status = 1);
    RETURN NULL;
END
$$;

DROP TRIGGER IF EXISTS item_reference_published ON item;
CREATE TRIGGER item_reference_published
    AFTER UPDATE OF status ON item
    FOR EACH ROW
    WHEN (OLD.status IS DISTINCT FROM NEW.status)
    EXECUTE FUNCTION item_reference_published_sync();
