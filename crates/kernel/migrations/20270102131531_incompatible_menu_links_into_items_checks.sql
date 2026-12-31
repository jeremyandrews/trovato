-- Menu links become items, 3 of 3: the checks and the end of the table (BG15
-- part 20).
--
-- Fails the upgrade, naming the site and a link, unless every link of every site
-- is a menu link item of that site under its own id, in its menu and on its
-- stage, with its text, its dates, the place the first file planned for it and
-- one revision. Then it drops the table with its triggers and what only the move
-- used, and gives the items the rules the table had.

-- The move has just made these rows. Without their numbers the planner takes the
-- links for a few and compares each with all.
ANALYZE item;
ANALYZE item_revision;

DO $$
DECLARE
    wrong RECORD;
BEGIN
    -- Joined by the ids alone, so that the planner hashes them: a comparison of the
    -- rows in the join made it read every item for every link.
    SELECT s.site, count(*) AS links, count(*) FILTER (WHERE s.done) AS moved,
           min(s.id::text) FILTER (WHERE NOT s.done) AS example
    INTO wrong
    FROM (
        SELECT b.machine_name AS site, l.id,
               COALESCE(
                   (i.tenant_id, i.type, i.title, i.created, i.changed, i.stage_id, i.menu_name, i.status, i.fields)
                   = (l.tenant_id, 'menu_link', l.title, l.created, l.changed, l.stage_id, l.menu_name, m.status, m.fields)
                   AND (SELECT array_agg(r.id) FROM item_revision r WHERE r.item_id = i.id)
                       = ARRAY[i.current_revision_id],
                   FALSE) AS done
        FROM menu_link l
        JOIN tenant b ON b.id = l.tenant_id
        LEFT JOIN menu_link_move m ON m.id = l.id
        LEFT JOIN item i ON i.id = l.id AND i.kind = 7
    ) s
    GROUP BY s.site
    HAVING count(*) <> count(*) FILTER (WHERE s.done)
    ORDER BY s.site LIMIT 1;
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

-- The menu links by the address they are written with: whether a menu has a link
-- with an address already, asked of every link that is written, and the links an
-- address leads somewhere else when it changes hands. A link to a page is found by
-- its reference besides. An address is indexed by its hash, since it may be longer
-- than an index entry holds. By site first: every site has a link to `/`.
--
-- Built here, in the file's transaction, and not CONCURRENTLY in one of its own:
-- the site is stopped meanwhile, and a concurrent build that is broken off leaves
-- an index that stops the next start.
CREATE INDEX idx_item_menu_link_written
    ON item (tenant_id, (md5(COALESCE(fields->>'_path', fields->'link'->>'uri')))) WHERE kind = 7;

-- ---------------------------------------------------------------------------
-- Which page a link leads to
-- ---------------------------------------------------------------------------

-- The page a link of `site` with these `fields` leads to: the one its written
-- address leads to, and when that leads nowhere the one it led to last, its
-- `target_item`. NULL when it leads to no page, also when its address leads to
-- something that is none. `menu_links_lead` keeps `target_item` the same page;
-- every delete of a page asks this.
CREATE FUNCTION menu_link_page(site UUID, fields JSONB) RETURNS UUID LANGUAGE sql STABLE AS $$
    SELECT COALESCE(
        menu_link_target(site, menu_link_written(fields)),
        CASE WHEN fields->'link'->>'target_item' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
              AND NOT EXISTS (SELECT 1 FROM url_alias a
                              WHERE a.tenant_id = site AND a.alias = menu_link_written(fields)
                                AND a.stage_id = '0193a5a0-0000-7000-8000-000000000001')
             THEN (fields->'link'->>'target_item')::uuid END)
$$;

-- The links written with one of the `addresses`, each of the site beside it, that
-- lead to another page than their fields say, and that page: `were` is where the
-- address led until now, if to a page, which a link follows when nobody has the
-- address any more.
CREATE FUNCTION menu_links_astray(sites UUID[], addresses TEXT[], were UUID[])
RETURNS TABLE (id UUID, written TEXT, page UUID)
LANGUAGE sql STABLE AS $$
    SELECT l.id, g.address, led.page
    FROM unnest(sites, addresses, were) AS g(site, address, was)
    JOIN item l ON l.kind = 7 AND l.tenant_id = g.site
         AND md5(COALESCE(l.fields->>'_path', l.fields->'link'->>'uri')) = md5(g.address)
         AND menu_link_written(l.fields) = g.address
    CROSS JOIN LATERAL (
        SELECT COALESCE(menu_link_page(l.tenant_id, l.fields),
                        CASE WHEN g.was IS NOT NULL
                              AND NOT EXISTS (SELECT 1 FROM url_alias a
                                              WHERE a.tenant_id = g.site AND a.alias = g.address
                                                AND a.stage_id = '0193a5a0-0000-7000-8000-000000000001')
                             THEN menu_link_target(g.site, '/item/' || g.was) END) AS page) led
    WHERE l.fields->'link'->>'target_item' IS DISTINCT FROM led.page::text
$$;

-- Point those links at their pages, in the transaction that changed the addresses:
-- their menus are locked first, as every writer of a link locks them, then the
-- links, and each gets a revision and its reference. `changed` stays: nobody
-- edited the link.
CREATE FUNCTION menu_links_lead(sites UUID[], addresses TEXT[], were UUID[]) RETURNS VOID
LANGUAGE plpgsql AS $$
DECLARE
    links UUID[];
BEGIN
    SELECT array_agg(a.id ORDER BY a.id) INTO links FROM menu_links_astray(sites, addresses, were) a;
    IF links IS NULL THEN
        RETURN;
    END IF;
    PERFORM 1 FROM menu m
    WHERE EXISTS (SELECT 1 FROM item l WHERE l.id = ANY (links)
                  AND l.tenant_id = m.tenant_id AND l.menu_name = m.name)
    ORDER BY m.tenant_id, m.name FOR NO KEY UPDATE OF m;
    PERFORM 1 FROM item l WHERE l.id = ANY (links) ORDER BY l.id FOR NO KEY UPDATE;
    -- Read again, now that nobody else writes them.
    WITH led AS MATERIALIZED (
        SELECT a.id, a.page,
               CASE WHEN a.page IS NULL
                    THEN (l.fields - '_path') || jsonb_build_object('link', jsonb_build_object('uri', a.written))
                    ELSE l.fields || jsonb_build_object('link', jsonb_build_object('target_item', a.page),
                                                        '_path', a.written) END AS fields
        FROM menu_links_astray(sites, addresses, were) a JOIN item l ON l.id = a.id
    ), made AS (
        INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                                   tenant_id, retention_days)
        -- After the version it follows, also within one second.
        SELECT gen_random_uuid(), l.id, l.author_id, l.title, l.status, led.fields,
               GREATEST(EXTRACT(EPOCH FROM clock_timestamp())::BIGINT, r.created + 1),
               'Its address leads somewhere else', l.tenant_id, l.retention_days
        FROM led JOIN item l ON l.id = led.id
        LEFT JOIN item_revision r ON r.id = l.current_revision_id
        RETURNING id, item_id, fields
    ), stored AS (
        UPDATE item l SET fields = made.fields, current_revision_id = made.id
        FROM made WHERE l.id = made.item_id
    ), gone AS (
        DELETE FROM item_reference r USING led
        WHERE r.source_id = led.id AND r.field = 'link' AND r.target_id IS DISTINCT FROM led.page
    )
    INSERT INTO item_reference (target_id, source_id, field, stage_id, source_live_published, tenant_id)
    SELECT led.page, l.id, 'link', l.stage_id,
           l.stage_id = '0193a5a0-0000-7000-8000-000000000001' AND l.status = 1, l.tenant_id
    FROM led JOIN item l ON l.id = led.id WHERE led.page IS NOT NULL
    ON CONFLICT DO NOTHING;
END;
$$;

-- Every writer of an address, whichever it is: a page's save, the address screens,
-- a publish, an import, a page's delete, which takes its addresses along, and a
-- plugin's own SQL. Only an address on Live leads a link anywhere.
CREATE FUNCTION url_alias_leads_menu_links() RETURNS TRIGGER LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    sites UUID[];
    addresses TEXT[];
    were UUID[];
BEGIN
    IF TG_OP = 'INSERT' THEN
        SELECT array_agg(n.tenant_id), array_agg(n.alias), array_agg(NULL::uuid)
        INTO sites, addresses, were
        FROM (SELECT DISTINCT tenant_id, alias FROM now_rows WHERE stage_id = live) n;
    ELSIF TG_OP = 'DELETE' THEN
        SELECT array_agg(o.tenant_id), array_agg(o.alias), array_agg(o.item_id)
        INTO sites, addresses, were
        FROM (SELECT DISTINCT ON (tenant_id, alias) tenant_id, alias, item_id
              FROM old_rows WHERE stage_id = live
              ORDER BY tenant_id, alias,
                       (language = (SELECT g.id FROM language g WHERE g.is_default)) DESC,
                       created DESC, id DESC) o;
    ELSE
        SELECT array_agg(c.tenant_id), array_agg(c.alias), array_agg(c.item_id)
        INTO sites, addresses, were
        FROM (SELECT DISTINCT ON (r.tenant_id, r.alias) r.tenant_id, r.alias, r.item_id
              FROM (SELECT o.tenant_id, o.alias, o.stage_id, o.item_id, o.language, o.created,
                           o.id, o.source, 1 AS was FROM old_rows o
                    UNION ALL
                    SELECT n.tenant_id, n.alias, n.stage_id, NULL, n.language, n.created,
                           n.id, n.source, 0 FROM now_rows n) r
              -- A row the statement left as it was, but for what leads nowhere.
              WHERE r.stage_id = live
                AND NOT EXISTS (SELECT 1 FROM old_rows o JOIN now_rows n ON n.id = o.id
                                WHERE o.id = r.id
                                  AND (o.tenant_id, o.alias, o.stage_id, o.source, o.language, o.created)
                                    = (n.tenant_id, n.alias, n.stage_id, n.source, n.language, n.created))
              ORDER BY r.tenant_id, r.alias, r.was DESC,
                       (r.language = (SELECT g.id FROM language g WHERE g.is_default)) DESC,
                       r.created DESC, r.id DESC) c;
    END IF;
    IF sites IS NOT NULL THEN
        PERFORM menu_links_lead(sites, addresses, were);
    END IF;
    RETURN NULL;
END;
$$;
CREATE TRIGGER url_alias_leads_inserted AFTER INSERT ON url_alias
    REFERENCING NEW TABLE AS now_rows
    FOR EACH STATEMENT EXECUTE FUNCTION url_alias_leads_menu_links();
CREATE TRIGGER url_alias_leads_updated AFTER UPDATE ON url_alias
    REFERENCING OLD TABLE AS old_rows NEW TABLE AS now_rows
    FOR EACH STATEMENT EXECUTE FUNCTION url_alias_leads_menu_links();
CREATE TRIGGER url_alias_leads_deleted AFTER DELETE ON url_alias
    REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION url_alias_leads_menu_links();

-- The addresses two pages of a site share and a link is written with: those another
-- default language may lead elsewhere.
CREATE FUNCTION menu_addresses_shared() RETURNS TABLE (site UUID, address TEXT)
LANGUAGE sql STABLE AS $$
    SELECT a.tenant_id, a.alias::text
    FROM (SELECT DISTINCT l.tenant_id, menu_link_written(l.fields) AS address FROM item l
          WHERE l.kind = 7) w
    JOIN url_alias a ON a.tenant_id = w.tenant_id AND a.alias = w.address
    WHERE a.stage_id = '0193a5a0-0000-7000-8000-000000000001'
    GROUP BY a.tenant_id, a.alias HAVING count(DISTINCT a.source) > 1
$$;

-- Of two pages with one address it is the default language's a link leads to, so
-- another default leads such a link to the other page.
CREATE FUNCTION default_language_leads_menu_links() RETURNS TRIGGER LANGUAGE plpgsql AS $$
DECLARE
    sites UUID[];
    addresses TEXT[];
    were UUID[];
BEGIN
    SELECT array_agg(s.site), array_agg(s.address), array_agg(NULL::uuid)
    INTO sites, addresses, were
    FROM menu_addresses_shared() s;
    IF sites IS NOT NULL THEN
        PERFORM menu_links_lead(sites, addresses, were);
    END IF;
    RETURN NULL;
END;
$$;
CREATE TRIGGER language_default_leads_menu_links AFTER UPDATE OF is_default ON language
    FOR EACH ROW WHEN (NEW.is_default AND NOT OLD.is_default)
    EXECUTE FUNCTION default_language_leads_menu_links();
CREATE TRIGGER language_new_default_leads_menu_links AFTER INSERT ON language
    FOR EACH ROW WHEN (NEW.is_default)
    EXECUTE FUNCTION default_language_leads_menu_links();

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
