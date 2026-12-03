-- B441: before the copy conversion (20261224000102), set aside the staged
-- copies it must not turn into pending revisions.
--
-- - A copy its own stage deletes (a `stage_deletion` record of the copy):
--   the stage meant the copy to go, so its content must never become a
--   pending revision a publish would make current. It goes now, as that
--   stage's publish would have removed it: with the stage's aliases and menu
--   links to its path, its comments, and its deletion record.
-- - A copy whose original (the Live row the conversion would choose) belongs
--   to another tenant, which only imported data can hold: its content must
--   not become a revision of another tenant's item, nor its comments and
--   file references move there. It leaves the group (`item_group_id` = its
--   own id) and stays on its stage as an item of its own tenant.
--
-- Ordered before the conversion, so a database migrating past both runs it
-- first. On one that converted its copies already, nothing is left to set
-- aside and it changes nothing. Prints what it set aside.
CREATE OR REPLACE FUNCTION stage_set_aside_unconvertible_copies(p_stage UUID DEFAULT NULL)
RETURNS JSONB AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    c RECORD;
    original_tenant UUID;
    copy_paths TEXT[];
    n_deleted INT := 0;
    n_detached INT := 0;
BEGIN
    FOR c IN
        SELECT i.id, i.stage_id, i.item_group_id, i.tenant_id
        FROM item i
        WHERE i.stage_id <> live
          AND (p_stage IS NULL OR i.stage_id = p_stage)
          AND EXISTS (SELECT 1 FROM item o WHERE o.item_group_id = i.item_group_id
                      AND o.stage_id = live AND o.id <> i.id)
        ORDER BY i.changed, i.id
    LOOP
        IF EXISTS (
            SELECT 1 FROM stage_deletion
            WHERE entity_type = 'item' AND stage_id = c.stage_id
              AND right(regexp_replace(lower(entity_id), '[^0-9a-f]', '', 'g'), 32)
                  = replace(c.id::text, '-', '')
        ) THEN
            copy_paths := ARRAY[
                '/item/' || c.id::text,
                '/item/' || upper(c.id::text),
                '/item/' || replace(c.id::text, '-', ''),
                '/item/' || upper(replace(c.id::text, '-', ''))
            ];
            DELETE FROM url_alias WHERE stage_id = c.stage_id AND source = ANY(copy_paths);
            DELETE FROM menu_link WHERE stage_id = c.stage_id AND path = ANY(copy_paths);
            DELETE FROM stage_deletion
            WHERE entity_type = 'item' AND stage_id = c.stage_id
              AND right(regexp_replace(lower(entity_id), '[^0-9a-f]', '', 'g'), 32)
                  = replace(c.id::text, '-', '');
            DELETE FROM item WHERE id = c.id;
            n_deleted := n_deleted + 1;
            CONTINUE;
        END IF;

        -- The original as the conversion chooses it.
        SELECT o.tenant_id INTO original_tenant FROM item o
        WHERE o.item_group_id = c.item_group_id AND o.stage_id = live AND o.id <> c.id
        ORDER BY (o.id = c.item_group_id) DESC, o.created, o.id
        LIMIT 1;
        IF original_tenant IS DISTINCT FROM c.tenant_id THEN
            UPDATE item SET item_group_id = id WHERE id = c.id;
            n_detached := n_detached + 1;
        END IF;
    END LOOP;

    RETURN jsonb_build_object(
        'copies_deleted_by_their_stage', n_deleted,
        'copies_of_another_tenant', n_detached
    );
END;
$$ LANGUAGE plpgsql;

DO $$
DECLARE
    report JSONB;
BEGIN
    report := stage_set_aside_unconvertible_copies(NULL);
    RAISE NOTICE 'B441 copies set aside before conversion: %', report;
END;
$$;
