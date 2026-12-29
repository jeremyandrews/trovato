-- Tiles become items, 3 of 3: the checks and the end of the table (BG15 part
-- 15).
--
-- Fails the upgrade, naming the site, unless every tile of every site is a tile
-- item of that site under its own id, with its label and dates and one revision,
-- and has the placement the first file planned for it. Then it drops the table
-- with its triggers, and what only the move used.
DO $$
DECLARE
    wrong RECORD;
BEGIN
    SELECT b.machine_name AS site, count(*) AS tiles, count(done.id) AS moved,
           min(t.id::text) FILTER (WHERE done.id IS NULL) AS example
    INTO wrong
    FROM tile t
    JOIN tenant b ON b.id = t.tenant_id
    LEFT JOIN LATERAL (
        SELECT i.id
        FROM tile_move m
        JOIN tile_placement p ON p.id = m.id AND p.tile_id = m.id
        JOIN item i ON i.id = m.id AND i.kind = 6
        WHERE m.id = t.id
          AND (i.tenant_id, i.type, i.title, i.created, i.changed, i.stage_id, i.status, i.fields)
              = (t.tenant_id, m.item_type, t.label, t.created, t.changed,
                 '0193a5a0-0000-7000-8000-000000000001', 1, m.fields)
          AND (p.tenant_id, p.machine_name, p.theme, p.region, p.weight, p.status, p.conditions)
              = (t.tenant_id, m.machine_name, '', t.region, t.weight, m.status, m.conditions)
          AND (SELECT array_agg(r.id) FROM item_revision r WHERE r.item_id = i.id)
              = ARRAY[i.current_revision_id]
    ) done ON TRUE
    GROUP BY b.machine_name
    HAVING count(*) <> count(done.id)
    ORDER BY b.machine_name LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'the site % has % tile(s), and % of them are items as they were: % is not',
            wrong.site, wrong.tiles, wrong.moved, wrong.example
            USING HINT = 'The tiles are all still in the table "tile". Start the upgrade again; if it fails again, restore the backup and see UPGRADING.md.';
    END IF;
END
$$;

DROP PROCEDURE tiles_into_items(INT);
DROP TABLE tile_move;

DROP TABLE tile;
DROP FUNCTION tile_moved();
DROP FUNCTION menu_tile_has_a_menu();
