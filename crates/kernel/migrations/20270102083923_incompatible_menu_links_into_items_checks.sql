-- Menu links become items, 3 of 3: the checks and the end of the table (BG15
-- part 20).
--
-- Fails the upgrade, naming the site and a link, unless every link of every site
-- is a menu link item of that site under its own id, in its menu and on its
-- stage, with its text, its dates, the place the first file planned for it and
-- one revision. Then it drops the table with its triggers and what only the move
-- used, and gives the items the rules the table had.
DO $$
DECLARE
    wrong RECORD;
BEGIN
    SELECT b.machine_name AS site, count(*) AS links, count(done.id) AS moved,
           min(l.id::text) FILTER (WHERE done.id IS NULL) AS example
    INTO wrong
    FROM menu_link l
    JOIN tenant b ON b.id = l.tenant_id
    LEFT JOIN LATERAL (
        SELECT i.id
        FROM menu_link_move m
        JOIN item i ON i.id = m.id AND i.kind = 7
        WHERE m.id = l.id
          AND (i.tenant_id, i.type, i.title, i.created, i.changed, i.stage_id, i.menu_name, i.status, i.fields)
              = (l.tenant_id, 'menu_link', l.title, l.created, l.changed, l.stage_id, l.menu_name, m.status, m.fields)
          AND (SELECT array_agg(r.id) FROM item_revision r WHERE r.item_id = i.id)
              = ARRAY[i.current_revision_id]
    ) done ON TRUE
    GROUP BY b.machine_name
    HAVING count(*) <> count(done.id)
    ORDER BY b.machine_name LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'the site % has % menu link(s), and % of them are items as they were: % is not',
            wrong.site, wrong.links, wrong.moved, wrong.example
            USING HINT = 'The links are all still in the table "menu_link". Start the upgrade again; if it fails again, restore the backup and see UPGRADING.md.';
    END IF;
END
$$;

DROP PROCEDURE menu_links_into_items(INT);
DROP TABLE menu_link_move;

DROP TABLE menu_link;
DROP FUNCTION menu_link_moved();
DROP FUNCTION menu_link_has_a_menu();
DROP FUNCTION menu_link_parent_rule();

-- ---------------------------------------------------------------------------
-- What the table kept
-- ---------------------------------------------------------------------------

-- A menu keeps its name while links are in it.
CREATE OR REPLACE FUNCTION menu_in_use_keeps_its_name() RETURNS TRIGGER AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM item
               WHERE tenant_id = OLD.tenant_id AND menu_name = OLD.name AND kind = 7) THEN
        RAISE EXCEPTION 'the menu % has links, so it keeps its name', OLD.name
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Where a link leads as it is written: what `menu_link.path` held.
CREATE FUNCTION menu_link_written(fields JSONB) RETURNS TEXT LANGUAGE sql IMMUTABLE AS $$
    SELECT COALESCE(fields->>'_path', fields->'link'->>'uri')
$$;

-- As `menu_link_has_a_menu` did (20261231144623_menu_records.sql): people and
-- files are answered by `menu::link_path`, and whatever else writes a link may
-- not give it a scheme that can run a script, or a control character, which a
-- browser drops from the middle of one. An address that is not changed is not
-- judged, nor one an undo puts back.
CREATE FUNCTION menu_link_address_rule() RETURNS TRIGGER AS $$
DECLARE
    path CONSTANT TEXT := menu_link_written(NEW.fields);
BEGIN
    IF (TG_OP = 'INSERT' OR path IS DISTINCT FROM menu_link_written(OLD.fields))
       AND (path ~ '[[:cntrl:]]'
            OR (path ~* '^[[:space:]]*[a-z][a-z0-9+.-]*:' AND path !~* '^(https?|mailto):'))
       AND COALESCE(current_setting('trovato.restoring_menu_link', TRUE), '') <> 'on' THEN
        RAISE EXCEPTION 'a menu link may lead to a path of this site or to an http, https or mailto address'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER item_menu_link_address
    AFTER INSERT OR UPDATE OF fields ON item
    FOR EACH ROW WHEN (NEW.kind = 7) EXECUTE FUNCTION menu_link_address_rule();

-- The link a link is under: of its own menu, or of another one of its site,
-- which it was under before links were items.
CREATE FUNCTION menu_link_above(fields JSONB) RETURNS UUID LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE WHEN above ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                THEN above::uuid END
    FROM (SELECT COALESCE(fields->>'parent', fields->>'_under') AS above) f
$$;

-- As `menu_link_parent_rule` did (20270101000854_menu_link_parent_rule.sql), but
-- for loops, which `content::menu_tree` refuses under the menu's lock: a link's
-- parent is on Live or on the link's own stage. Deferred, since a transaction may
-- pass through a state the rule refuses. Two that each read an allowed tree could
-- still store what it refuses between them, so a commit that hangs a link, or
-- moves one off a stage, takes one lock first and reads after it.
--
-- Nothing stored is judged: a parent on another stage from before stays until
-- somebody moves one of the two.
CREATE FUNCTION menu_link_stage_rule() RETURNS TRIGGER AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    above UUID;
    link RECORD;
    parent_stage UUID;
BEGIN
    above := menu_link_above(NEW.fields);
    IF TG_OP = 'UPDATE' THEN
        IF NEW.stage_id = OLD.stage_id AND above IS NOT DISTINCT FROM menu_link_above(OLD.fields) THEN
            RETURN NULL;
        END IF;
    ELSIF above IS NULL THEN
        RETURN NULL;
    END IF;
    -- At the top level and on Live, which any link may hang under.
    IF above IS NULL AND NEW.stage_id = live THEN
        RETURN NULL;
    END IF;

    IF current_setting('transaction_isolation') NOT IN ('read committed', 'read uncommitted') THEN
        RAISE EXCEPTION 'menu link % needs a read committed transaction: its parent cannot be checked in a % one', NEW.id, current_setting('transaction_isolation')
            USING ERRCODE = 'feature_not_supported', TABLE = 'item';
    END IF;

    PERFORM pg_advisory_xact_lock(hashtext('menu_link_parent_rule'));

    -- The row as the transaction leaves it: a later statement may have changed
    -- or deleted it.
    SELECT i.id, i.tenant_id, i.stage_id, menu_link_above(i.fields) AS above INTO link
    FROM item i WHERE i.id = NEW.id AND i.kind = 7;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF link.above IS NOT NULL THEN
        SELECT p.stage_id INTO parent_stage FROM item p WHERE p.id = link.above AND p.kind = 7;
        IF parent_stage <> live AND parent_stage <> link.stage_id THEN
            RAISE EXCEPTION 'the parent of menu link % is on another stage: a parent must be on Live or on the link''s own stage', link.id
                USING ERRCODE = 'check_violation', CONSTRAINT = 'menu_link_parent_stage', TABLE = 'item';
        END IF;
    END IF;
    IF link.stage_id <> live THEN
        PERFORM 1 FROM item c
        WHERE c.tenant_id = link.tenant_id AND c.kind = 7 AND c.stage_id <> link.stage_id
          AND menu_link_above(c.fields) = link.id;
        IF FOUND THEN
            RAISE EXCEPTION 'menu link % has links under it on another stage: a parent must be on Live or on the link''s own stage', link.id
                USING ERRCODE = 'check_violation', CONSTRAINT = 'menu_link_parent_stage', TABLE = 'item';
        END IF;
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;
CREATE CONSTRAINT TRIGGER item_menu_link_stage
    AFTER INSERT OR UPDATE OF fields, stage_id ON item
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (NEW.kind = 7) EXECUTE FUNCTION menu_link_stage_rule();

-- `seed_site_main_menu` as `20270101231033` made it, but for the links, which are
-- items. Their ids are the ones they had, made of the site and the path.
CREATE OR REPLACE FUNCTION seed_site_main_menu(site UUID) RETURNS BOOLEAN AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    at CONSTANT BIGINT := EXTRACT(EPOCH FROM NOW())::BIGINT;
    tile_name CONSTANT TEXT := 'main_menu';
    tile_id CONSTANT UUID := md5(site::text || ':main_menu')::uuid;
    language_id TEXT;
    link RECORD;
    link_id UUID;
    target UUID;
    translated TEXT;
    tile_label TEXT := 'Main menu';
    posts BOOLEAN;
BEGIN
    IF EXISTS (SELECT 1 FROM item WHERE tenant_id = site AND menu_name = 'main' AND kind = 7) THEN
        RETURN FALSE;
    END IF;

    -- Whether the site runs the plugin, as `plugin::site_plugins` decides it.
    SELECT EXISTS (SELECT 1 FROM plugin_status WHERE name = 'trovato_blog' AND status = 1)
       AND CASE COALESCE((SELECT policy FROM plugin_site_policy WHERE plugin = 'trovato_blog'),
                         'required')
               WHEN 'required' THEN TRUE
               WHEN 'network_only' THEN site = '0193a5a0-0001-7000-8000-000000000001'
               WHEN 'site_choice' THEN EXISTS (
                   SELECT 1 FROM plugin_tenant
                   WHERE plugin = 'trovato_blog' AND tenant_id = site AND enabled)
               ELSE EXISTS (
                   SELECT 1 FROM plugin_tenant
                   WHERE plugin = 'trovato_blog' AND tenant_id = site AND enabled
                     AND set_by = 'operator')
           END
      INTO posts;

    -- The menu, held as every writer of its links holds it.
    PERFORM keep_menu(site, 'main');
    PERFORM 1 FROM menu m WHERE m.tenant_id = site AND m.name = 'main' FOR NO KEY UPDATE;

    -- Titles in the default language, where the translations plugin's table is
    -- there and has them.
    IF to_regclass('locale_string') IS NOT NULL THEN
        SELECT id INTO language_id FROM language WHERE is_default;
    END IF;

    FOR link IN
        SELECT title, path, weight
        FROM (VALUES ('Home', '/', 0, TRUE),
                     ('Blog', '/blog', 10, posts)) AS l (title, path, weight, wanted)
        WHERE wanted
    LOOP
        translated := NULL;
        IF language_id IS NOT NULL THEN
            EXECUTE 'SELECT translation FROM locale_string '
                    'WHERE source = $1 AND language = $2 AND context = '''' AND translation <> '''''
                INTO translated USING link.title, language_id;
        END IF;
        -- The id says which link this is, so an import that brings the site's
        -- own menu can take exactly these away (`services::site_menu`).
        link_id := md5(site::text || ':main_menu:' || link.path)::uuid;
        target := menu_link_target(site, link.path);
        INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id,
                          language, item_group_id, tenant_id, menu_name)
        VALUES (link_id, 'menu_link', left(COALESCE(translated, link.title), 255),
                '00000000-0000-0000-0000-000000000000', 1, at, at,
                CASE WHEN target IS NULL
                     THEN jsonb_build_object('link', jsonb_build_object('uri', link.path), 'weight', link.weight)
                     ELSE jsonb_build_object('link', jsonb_build_object('target_item', target),
                                             'weight', link.weight, '_path', link.path) END,
                live, COALESCE((SELECT id FROM language WHERE is_default), 'en'), link_id, site, 'main')
        ON CONFLICT DO NOTHING;
        CONTINUE WHEN NOT FOUND;
        WITH made AS (
            INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                                       tenant_id)
            SELECT gen_random_uuid(), i.id, i.author_id, i.title, i.status, i.fields, at,
                   'Initial revision', site
            FROM item i WHERE i.id = link_id
            RETURNING id
        )
        UPDATE item SET current_revision_id = made.id FROM made WHERE item.id = link_id;
        IF target IS NOT NULL THEN
            INSERT INTO item_reference (target_id, source_id, field, stage_id,
                                        source_live_published, tenant_id)
            VALUES (target, link_id, 'link', live, TRUE, site) ON CONFLICT DO NOTHING;
        END IF;
    END LOOP;

    -- The site remembers the tile's name, which is what tells a page that a
    -- tile draws the menu and its header does not (`services::site_menu`).
    -- With a tile that draws it already there is only that to say; with a tile
    -- of that name that draws something else, the header keeps the menu.
    IF NOT EXISTS (
        SELECT 1 FROM tile_placement p JOIN item i ON i.id = p.tile_id
        WHERE p.tenant_id = site AND p.status = 1 AND p.theme = ''
          AND i.status = 1 AND i.type = 'menu'
          AND COALESCE(i.fields->>'menu', 'main') = 'main'
          AND COALESCE(i.fields->>'display', '') IN ('', 'main_nav')
    ) THEN
        IF EXISTS (SELECT 1 FROM tile_placement
                   WHERE tenant_id = site AND machine_name = tile_name) THEN
            RETURN TRUE;
        END IF;
        IF language_id IS NOT NULL THEN
            translated := NULL;
            EXECUTE 'SELECT translation FROM locale_string '
                    'WHERE source = $1 AND language = $2 AND context = '''' AND translation <> '''''
                INTO translated USING tile_label, language_id;
            tile_label := left(COALESCE(translated, tile_label), 255);
        END IF;
        INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id,
                          language, item_group_id, tenant_id)
        VALUES (tile_id, 'menu', tile_label, '00000000-0000-0000-0000-000000000000', 1, at, at,
                '{"menu": "main", "display": "main_nav"}', live,
                COALESCE((SELECT id FROM language WHERE is_default), 'en'), tile_id, site);
        WITH made AS (
            INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                                       tenant_id)
            SELECT gen_random_uuid(), i.id, i.author_id, i.title, i.status, i.fields, at,
                   'Initial revision', site
            FROM item i WHERE i.id = tile_id
            RETURNING id
        )
        UPDATE item SET current_revision_id = made.id FROM made WHERE item.id = tile_id;
        INSERT INTO tile_placement (id, tenant_id, machine_name, tile_id, region)
        VALUES (tile_id, site, tile_name, tile_id, 'navigation');
    END IF;
    INSERT INTO site_config (tenant_id, key, value, updated)
    VALUES (site, 'theme_tiles_placed', jsonb_build_array(tile_name), NOW())
    ON CONFLICT (tenant_id, key) DO UPDATE
        SET value = CASE WHEN site_config.value @> EXCLUDED.value THEN site_config.value
                         ELSE site_config.value || EXCLUDED.value END,
            updated = NOW();
    RETURN TRUE;
END;
$$ LANGUAGE plpgsql;

-- ---------------------------------------------------------------------------
-- A stage that is converted late
-- ---------------------------------------------------------------------------

-- `stage_retire_item_copies` and `stage_set_aside_unconvertible_copies`
-- (20261224000102, 20261224000100) are kept so that one stage can be converted
-- again, and each has a statement on `menu_link`: the first leads the stage's
-- links to an old copy to its original, the second takes them away. They do the
-- same to the items, a link that changes with a new revision as every item, and
-- nothing else in the two changes.
DO $$
DECLARE
    body TEXT := pg_get_functiondef('stage_retire_item_copies(uuid)'::regprocedure);
    old TEXT := substring(body FROM '        UPDATE menu_link SET path = original_path[^;]*;');
BEGIN
    IF old IS NULL THEN
        RAISE EXCEPTION 'stage_retire_item_copies() is not the function this upgrade changes';
    END IF;
    -- The count is the links'.
    EXECUTE replace(body, old, $new$        INSERT INTO item_reference (target_id, source_id, field, stage_id,
                                    source_live_published, tenant_id)
        SELECT original, l.id, 'link', l.stage_id, FALSE, l.tenant_id
        FROM item l
        WHERE l.kind = 7 AND l.tenant_id = c.tenant_id AND l.stage_id = c.stage_id
          AND menu_link_written(l.fields) = ANY(copy_paths)
        ON CONFLICT DO NOTHING;
        WITH made AS (
            INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                                       tenant_id, retention_days)
            SELECT gen_random_uuid(), l.id, l.author_id, l.title, l.status,
                   l.fields || jsonb_build_object(
                       'link', jsonb_build_object('target_item', original), '_path', original_path),
                   EXTRACT(EPOCH FROM NOW())::BIGINT,
                   'It leads to the original of a stage copy', l.tenant_id, l.retention_days
            FROM item l
            WHERE l.kind = 7 AND l.tenant_id = c.tenant_id AND l.stage_id = c.stage_id
              AND menu_link_written(l.fields) = ANY(copy_paths)
            RETURNING id, item_id, fields, created
        )
        UPDATE item l SET fields = made.fields, changed = made.created, current_revision_id = made.id
        FROM made WHERE l.id = made.item_id;$new$);

    body := pg_get_functiondef('stage_set_aside_unconvertible_copies(uuid)'::regprocedure);
    old := substring(body FROM '            DELETE FROM menu_link WHERE[^;]*;');
    IF old IS NULL THEN
        RAISE EXCEPTION 'stage_set_aside_unconvertible_copies() is not the function this upgrade changes';
    END IF;
    -- What was under such a link is at the top level then, as the table had it.
    EXECUTE replace(body, old, $new$            WITH made AS (
                INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created,
                                           log, tenant_id, retention_days)
                SELECT gen_random_uuid(), l.id, l.author_id, l.title, l.status,
                       l.fields - 'parent' - '_under', EXTRACT(EPOCH FROM NOW())::BIGINT,
                       'The link it was under is deleted', l.tenant_id, l.retention_days
                FROM item l JOIN item gone ON gone.id = menu_link_above(l.fields)
                WHERE l.kind = 7 AND l.tenant_id = c.tenant_id
                  AND gone.kind = 7 AND gone.tenant_id = c.tenant_id AND gone.stage_id = c.stage_id
                  AND menu_link_written(gone.fields) = ANY(copy_paths)
                RETURNING id, item_id, fields, created
            )
            UPDATE item l SET fields = made.fields, changed = made.created, current_revision_id = made.id
            FROM made WHERE l.id = made.item_id;
            DELETE FROM item
            WHERE kind = 7 AND tenant_id = c.tenant_id AND stage_id = c.stage_id
              AND menu_link_written(fields) = ANY(copy_paths);$new$);
END
$$;
