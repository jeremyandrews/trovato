-- BG57s9: every site has its own stages, 3 of 4: the publish records.
--
-- trovato:contract 0.107.0: no release reads these but the files beside it
--
-- A publish of a network stage carried what every site had in it, and is recorded
-- once, with what an undo puts back. The record becomes one for each site it
-- carried something of, with that site's entries alone: each site undoes its own
-- part, and reads no title of another. The main site's part keeps the record's id,
-- and so does the one site's of a record that is one site's alone.

SELECT stage_tables_lock(ARRAY['stage_publish'], '{}');

-- Each record's entities, with their sites.
CREATE TEMPORARY TABLE publish_entity ON COMMIT DROP AS
SELECT p.id AS publish_id, e.entity, e.site
FROM stage_publish p
CROSS JOIN LATERAL stage_publish_entities(p.undo, p.groups, p.items) e;
CREATE INDEX ON publish_entity (publish_id, entity);

-- The parts of each record: its entities' sites, and those of the publish it undid,
-- so that what was undone stays undone on every site.
CREATE TEMPORARY TABLE publish_part ON COMMIT DROP AS
WITH RECURSIVE own AS (
    SELECT publish_id, site FROM publish_entity
    UNION
    SELECT u.id, o.site FROM own o JOIN stage_publish u ON u.undoes = o.publish_id
), sites AS (
    SELECT publish_id, site FROM own
    UNION ALL
    SELECT p.id, '0193a5a0-0001-7000-8000-000000000001' FROM stage_publish p
    WHERE NOT EXISTS (SELECT 1 FROM own o WHERE o.publish_id = p.id)
)
SELECT publish_id, site,
       CASE WHEN row_number() OVER (PARTITION BY publish_id
                ORDER BY site <> '0193a5a0-0001-7000-8000-000000000001', site) = 1
            THEN publish_id ELSE gen_random_uuid() END AS id,
       count(*) OVER (PARTITION BY publish_id) AS parts
FROM sites;
CREATE UNIQUE INDEX ON publish_part (publish_id, site);

-- `p_text` with the site's copies for the network's stages it names.
CREATE FUNCTION stage_ids_of_site(p_text TEXT, p_site UUID) RETURNS TEXT LANGUAGE plpgsql STABLE AS $$
DECLARE
    s RECORD;
BEGIN
    FOR s IN SELECT copied_from, tag_id FROM site_stage
             WHERE tenant_id = p_site AND copied_from IS NOT NULL LOOP
        p_text := replace(p_text, s.copied_from::text, s.tag_id::text);
    END LOOP;
    RETURN p_text;
END;
$$;

DO $$
DECLARE
    main CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    part RECORD;
    r stage_publish;
    entities UUID[];
    others UUID[];
    others_paths TEXT[];
    steps JSONB;
    conflicts JSONB;
    overwritten JSONB;
    own_stage UUID;
BEGIN
    -- The records as they were: a part is made from the whole.
    CREATE TEMPORARY TABLE publish_whole ON COMMIT DROP AS
    SELECT p.* FROM stage_publish p
    WHERE EXISTS (SELECT 1 FROM publish_part x WHERE x.publish_id = p.id AND (x.site <> main OR x.parts > 1));
    CREATE INDEX ON publish_whole (id);

    FOR part IN SELECT x.* FROM publish_part x JOIN publish_whole w ON w.id = x.publish_id LOOP
        SELECT * INTO r FROM publish_whole WHERE id = part.publish_id;
        SELECT COALESCE(array_agg(entity) FILTER (WHERE site = part.site), '{}'),
               COALESCE(array_agg(entity) FILTER (WHERE site <> part.site), '{}')
          INTO entities, others
          FROM publish_entity WHERE publish_id = part.publish_id;
        -- An address's conflict names its path.
        SELECT COALESCE(array_agg(e->>'conflict_key'), '{}') INTO others_paths
          FROM jsonb_array_elements(json_list(r.groups)) g, jsonb_array_elements(json_list(g->'entries')) e
         WHERE stage_entity_uuid(e->>'key') = ANY (others) AND e->>'conflict_key' LIKE 'url\_alias:%';

        r.undo := (SELECT COALESCE(jsonb_agg(u ORDER BY n), '[]') FROM jsonb_array_elements(json_list(r.undo))
                   WITH ORDINALITY AS x(u, n) WHERE stage_entity_uuid(u->>'key') = ANY (entities));
        r.items := (SELECT COALESCE(jsonb_agg(i ORDER BY n), '[]') FROM jsonb_array_elements(json_list(r.items))
                    WITH ORDINALITY AS x(i, n) WHERE stage_entity_uuid(i->>'item_id') = ANY (entities));
        r.groups := (SELECT COALESCE(jsonb_agg(jsonb_set(g, '{entries}', kept.entries) ORDER BY n), '[]')
                     FROM jsonb_array_elements(json_list(r.groups)) WITH ORDINALITY AS x(g, n)
                     CROSS JOIN LATERAL (
                         SELECT jsonb_agg(e ORDER BY m) AS entries
                         FROM jsonb_array_elements(json_list(g->'entries')) WITH ORDINALITY AS y(e, m)
                         WHERE stage_entity_uuid(e->>'key') = ANY (entities)) kept
                     WHERE kept.entries IS NOT NULL);
        IF part.parts > 1 THEN
            steps := (SELECT COALESCE(jsonb_agg(s ORDER BY n), '[]')
                      FROM jsonb_array_elements(json_list(r.plan->'steps')) WITH ORDINALITY AS x(s, n)
                      CROSS JOIN LATERAL (SELECT stage_entity_uuid(COALESCE(s->>'item', s->>'id', s->>'entity_id')) AS id) i
                      WHERE CASE WHEN part.site = main THEN i.id IS NULL OR i.id <> ALL (others)
                                 ELSE i.id = ANY (entities) END);
            conflicts := (SELECT COALESCE(jsonb_agg(c ORDER BY n), '[]')
                          FROM jsonb_array_elements(json_list(r.plan->'conflicts')) WITH ORDINALITY AS x(c, n)
                          CROSS JOIN LATERAL (SELECT stage_entity_uuid(c->>'entity_id') AS id,
                                                     (c->>'entity_type') || ':' || (c->>'entity_id') AS key) i
                          WHERE CASE WHEN part.site = main
                                     THEN (i.id IS NULL OR i.id <> ALL (others)) AND i.key <> ALL (others_paths)
                                     ELSE i.id = ANY (entities) OR EXISTS (
                                         SELECT 1 FROM jsonb_array_elements(json_list(r.groups)) g, jsonb_array_elements(json_list(g->'entries')) e
                                         WHERE e->>'conflict_key' = i.key) END);
            r.plan := r.plan || jsonb_build_object('steps', steps, 'conflicts', conflicts);
            IF jsonb_typeof(r.resolution->'per_entity') = 'object' THEN
                overwritten := (SELECT COALESCE(jsonb_object_agg(k.key, k.value), '{}')
                                FROM jsonb_each(r.resolution->'per_entity') k
                                WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(conflicts) c
                                              WHERE (c->>'entity_type') || ':' || (c->>'entity_id') = k.key));
                r.resolution := jsonb_build_object('per_entity', overwritten);
            END IF;
            r.counts := jsonb_build_object(
                'items_published', (SELECT count(*) FROM jsonb_array_elements(steps) s
                                    WHERE s->>'step' IN ('move_item', 'publish_revision')),
                'items_deleted', (SELECT count(*) FROM jsonb_array_elements(steps) s
                                  WHERE s->>'step' = 'delete_item'),
                'dependents_published', (SELECT count(*) FROM jsonb_array_elements(steps) s
                                         WHERE s->>'step' IN ('move_alias', 'move_menu_link', 'delete_alias', 'delete_menu_link')),
                'conflicts', jsonb_array_length(conflicts),
                'skipped', CASE WHEN r.counts->'skipped' = '0' THEN 0 ELSE
                    (SELECT count(DISTINCT (c->>'entity_type') || ':' || (c->>'entity_id'))
                     FROM jsonb_array_elements(conflicts) c
                     WHERE NOT COALESCE(r.resolution->'per_entity', '{}') ? ((c->>'entity_type') || ':' || (c->>'entity_id'))) END);
        END IF;

        -- The publish it undid, and the one that undid it, on the same site.
        r.undoes := COALESCE((SELECT x.id FROM publish_part x WHERE x.publish_id = r.undoes AND x.site = part.site),
                             CASE WHEN NOT EXISTS (SELECT 1 FROM publish_part x WHERE x.publish_id = r.undoes)
                                  THEN r.undoes END);
        r.undone_by := COALESCE((SELECT x.id FROM publish_part x WHERE x.publish_id = r.undone_by AND x.site = part.site),
                                CASE WHEN NOT EXISTS (SELECT 1 FROM publish_part x WHERE x.publish_id = r.undone_by)
                                     THEN r.undone_by END);

        IF part.site <> main THEN
            r.undo := stage_ids_of_site(r.undo::text, part.site)::jsonb;
            r.groups := stage_ids_of_site(r.groups::text, part.site)::jsonb;
            r.plan := stage_ids_of_site(r.plan::text, part.site)::jsonb;
            r.stage_id := COALESCE((SELECT tag_id FROM site_stage
                                    WHERE tenant_id = part.site AND copied_from = r.stage_id), r.stage_id);
            SELECT tag_id INTO own_stage FROM site_stage
            WHERE tenant_id = part.site AND copied_from = r.undo_stage_id;
            IF r.undo_stage_id IS NOT NULL AND own_stage IS NULL THEN
                -- Nothing of the site is on it: the undo is prepared again when asked for.
                r.undo_stage_digest := NULL;
            END IF;
            r.undo_stage_id := own_stage;
        END IF;
        IF r.undo_stage_id IS NOT NULL
           AND EXISTS (SELECT 1 FROM stage_undo_ready WHERE publish_id = part.publish_id) THEN
            r.undo_stage_digest := stage_undo_digest(r.undo_stage_id);
        END IF;
        r.tenant_id := part.site;
        -- The release before, publishing while the upgrade ran, can leave a part whose
        -- site has no copy of the stage: to that site the stage is one that is gone.
        IF NOT stage_is_open_to(r.stage_id, part.site) THEN
            r.stage_id := gen_random_uuid();
        END IF;
        IF NOT stage_is_open_to(r.undo_stage_id, part.site) THEN
            r.undo_stage_id := NULL;
            r.undo_stage_digest := NULL;
        END IF;

        IF part.id = part.publish_id THEN
            DELETE FROM stage_publish WHERE id = part.id;
        END IF;
        r.id := part.id;
        INSERT INTO stage_publish SELECT (r).*;
    END LOOP;
END;
$$;

UPDATE stage_publish SET tenant_id = '0193a5a0-0001-7000-8000-000000000001' WHERE tenant_id IS NULL;

-- A generated stage whose whole undo went to other sites holds nothing any more.
DELETE FROM category_tag t
USING stage_config c
WHERE c.tag_id = t.id AND c.machine_name LIKE 'undo\_%' AND NOT c.is_default
  AND t.tenant_id = '0193a5a0-0001-7000-8000-000000000001'
  AND EXISTS (SELECT 1 FROM site_stage s WHERE s.copied_from = t.id)
  AND NOT EXISTS (SELECT 1 FROM stage_publish p WHERE p.undo_stage_id = t.id)
  AND NOT EXISTS (SELECT 1 FROM item i WHERE i.stage_id = t.id)
  AND NOT EXISTS (SELECT 1 FROM url_alias a WHERE a.stage_id = t.id)
  AND NOT EXISTS (SELECT 1 FROM stage_deletion d WHERE d.stage_id = t.id)
  AND NOT EXISTS (SELECT 1 FROM stage_item_revision r WHERE r.stage_id = t.id)
  AND NOT EXISTS (SELECT 1 FROM config_stage_association a WHERE a.stage_id = t.id);

CREATE INDEX stage_publish_site ON stage_publish (tenant_id, finished);

DROP TABLE stage_undo_ready;
DROP FUNCTION stage_ids_of_site(TEXT, UUID);
DROP FUNCTION stage_undo_digest(UUID);
DROP FUNCTION stage_publish_entities(JSONB, JSONB, JSONB);
DROP FUNCTION stage_publish_entry_site(TEXT, JSONB);
