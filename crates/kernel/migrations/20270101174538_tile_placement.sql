-- Tile placements (BG15 part 14): where a tile item is drawn, any number of
-- times, each with conditions of its own (`models::tile_conditions`).
--
--   `machine_name`: 128, as `tile.machine_name` is, so every tile's fits when
--     the tiles move (BG15 part 15).
--   `theme`: the theme it is drawn under, '' for every one.
--   `region`: kept, not checked against the theme, so a placement outlives a
--     theme switch.
--   `conditions`: a `TileConditions`, checked when it is saved.
--
-- Nothing draws a page from here yet: pages still draw from `tile`.
--
-- Compatible: a new table, and a trigger on `item` that only refuses to move
-- a tile that is placed to another site, which no release does.

CREATE TABLE tile_placement (
    id           UUID PRIMARY KEY,
    tenant_id    UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    machine_name VARCHAR(128) NOT NULL,
    tile_id      UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    theme        VARCHAR(64) NOT NULL DEFAULT '',
    region       VARCHAR(64) NOT NULL,
    weight       INTEGER NOT NULL DEFAULT 0,
    status       SMALLINT NOT NULL DEFAULT 1 CHECK (status IN (0, 1)),
    conditions   JSONB NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(conditions) = 'object'),
    CONSTRAINT tile_placement_machine_name UNIQUE (tenant_id, machine_name)
);

-- The placements of a page's regions.
CREATE INDEX tile_placement_region ON tile_placement (tenant_id, theme, region, weight);
-- The cascade of an item's deletion.
CREATE INDEX tile_placement_tile ON tile_placement (tile_id);

-- What a placement places is a tile item of its own site, whatever writes it.
-- The item is held until the write commits, so it does not change its site
-- under a placement on its way in.
CREATE FUNCTION tile_placement_of_its_site() RETURNS TRIGGER AS $$
BEGIN
    PERFORM 1 FROM item
    WHERE id = NEW.tile_id AND tenant_id = NEW.tenant_id AND kind = 6 FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the site has no tile %', NEW.tile_id
            USING ERRCODE = 'foreign_key_violation', CONSTRAINT = 'tile_placement_of_its_site';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER tile_placement_of_its_site_insert
    BEFORE INSERT ON tile_placement
    FOR EACH ROW EXECUTE FUNCTION tile_placement_of_its_site();

CREATE TRIGGER tile_placement_of_its_site_update
    BEFORE UPDATE OF tile_id, tenant_id ON tile_placement
    FOR EACH ROW WHEN ((OLD.tile_id, OLD.tenant_id) IS DISTINCT FROM (NEW.tile_id, NEW.tenant_id))
    EXECUTE FUNCTION tile_placement_of_its_site();

-- The other side: a tile that is placed stays on its site. Holding an item
-- leaves no new version of it, so a transaction that keeps the view of the
-- database it began with could move the tile without seeing a placement
-- committed since. Only one that looks again at each statement may move a tile.
CREATE FUNCTION item_placed_keeps_its_site() RETURNS TRIGGER AS $$
BEGIN
    IF current_setting('transaction_isolation') NOT IN ('read committed', 'read uncommitted') THEN
        RAISE EXCEPTION 'tile % can move to another site only in a read committed transaction', OLD.id
            USING ERRCODE = 'foreign_key_violation', CONSTRAINT = 'tile_placement_of_its_site';
    END IF;
    IF EXISTS (SELECT 1 FROM tile_placement WHERE tile_id = OLD.id) THEN
        RAISE EXCEPTION 'tile % is placed on its site, so it cannot move to another', OLD.id
            USING ERRCODE = 'foreign_key_violation', CONSTRAINT = 'tile_placement_of_its_site';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER item_placed_keeps_its_site
    BEFORE UPDATE OF tenant_id ON item
    FOR EACH ROW WHEN (OLD.kind = 6 AND OLD.tenant_id IS DISTINCT FROM NEW.tenant_id)
    EXECUTE FUNCTION item_placed_keeps_its_site();
