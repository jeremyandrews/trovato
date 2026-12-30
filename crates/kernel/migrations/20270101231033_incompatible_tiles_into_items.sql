-- Tiles become items, 1 of 3: the plan and the procedure (BG15 part 15).
--
-- After the three files a tile is an item of kind `tile`
-- (20270101110847_tile_kind.sql) with one placement
-- (20270101174538_tile_placement.sql), both with the id the tile had. This file
-- works out what each tile becomes, in one transaction;
-- `..._tiles_into_items_move.sql` runs the procedure in batches;
-- `..._tiles_into_items_checks.sql` checks that every tile is there, site by
-- site, and drops the table.
--
-- What this file does:
--
--   1. Reads every tile's settings and visibility and writes down, in
--      `tile_move`, what they become. A setting is a field of its own, and a
--      rule is one of `models::tile_conditions`, whose patterns read more than a
--      final `*`: each keeps its meaning (`tile_move_pattern`).
--   2. Stops the upgrade, naming the tile, when a rule cannot be read as one, is
--      longer than a placement may hold, or an item has the tile's id. Nothing
--      is changed then, and the release before this still runs.
--   3. Says in the log, as a warning naming the tile and its site, each thing it
--      did not carry over as it stood (UPGRADING.md lists them). At the level of
--      a notice the server's log would leave it out.
--   4. Refuses writes to `tile` from here on, so that nothing is written behind
--      the move. The site is stopped meanwhile (UPGRADING.md).
--   5. Makes what gave a new site its menu tile, what gave a menu tile's menu
--      its record, and what deleted a site's tiles with it, do so for the items.
--   6. The procedure.
--
-- Every rule here is said once more in Rust, for tiles that come from a form, a
-- tool or a file (`models::tile_store`); `tile_move_test` holds the two together.

-- ---------------------------------------------------------------------------
-- What a rule and a setting become
-- ---------------------------------------------------------------------------

-- `p` with its percent encoded bytes decoded: a pattern is matched against the
-- path decoded. As it stands when they are no text.
CREATE FUNCTION tile_move_decoded(p TEXT) RETURNS TEXT
LANGUAGE plpgsql IMMUTABLE STRICT AS $$
BEGIN
    IF p !~ '%[0-9A-Fa-f]{2}' THEN
        RETURN p;
    END IF;
    RETURN (SELECT convert_from(string_agg(
                CASE WHEN part.m[1] ~ '^%[0-9A-Fa-f]{2}$' THEN decode(substr(part.m[1], 2), 'hex')
                     ELSE convert_to(part.m[1], 'UTF8') END, ''::bytea ORDER BY part.at), 'UTF8')
            FROM regexp_matches(p, '(%[0-9A-Fa-f]{2}|[^%]+|%)', 'g') WITH ORDINALITY AS part(m, at));
EXCEPTION WHEN character_not_in_repertoire OR untranslatable_character THEN
    RETURN p;
END;
$$;

-- A path rule as the grammar of a placement writes it: a final `*` matched
-- anything, `/` too, and every other character itself.
CREATE FUNCTION tile_move_pattern(p TEXT) RETURNS TEXT
LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT regexp_replace(
               tile_move_decoded(CASE WHEN right(p, 1) = '*' THEN left(p, -1) ELSE p END),
               '([\\*?{}[\]])', '\\\1', 'g')
           || CASE WHEN right(p, 1) = '*' THEN '**' ELSE '' END
$$;

-- `stop` says why the rules cannot be read; `hidden`, that they hid the tile on
-- every page.
CREATE FUNCTION tile_move_conditions(
    visibility JSONB, OUT conditions JSONB, OUT hidden BOOLEAN, OUT notes TEXT[], OUT stop TEXT
) LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    rule TEXT;
    given JSONB;
    texts TEXT[];
    unmet TEXT;
BEGIN
    conditions := '{}';
    hidden := FALSE;
    notes := '{}';
    IF jsonb_typeof(visibility) IS DISTINCT FROM 'object' THEN
        stop := 'its visibility is not an object';
        RETURN;
    END IF;
    FOR rule, given IN SELECT * FROM jsonb_each(visibility) LOOP
        IF rule = 'audience' THEN
            IF jsonb_typeof(given) <> 'string' THEN
                stop := 'its audience is not a text';
                RETURN;
            END IF;
            IF given IN ('"anonymous"', '"authenticated"') THEN
                conditions := conditions || jsonb_build_object('audience', given);
            ELSIF given NOT IN ('""', '"anyone"') THEN
                notes := notes || format('its audience %s was no rule and is dropped', given);
            END IF;
        ELSIF rule IN ('roles', 'item_types', 'paths', 'paths_exclude') THEN
            IF jsonb_typeof(given) <> 'array'
               OR jsonb_path_exists(given, 'strict $[*] ? (@.type() != "string")') THEN
                stop := format('its %s are not a list of texts', rule);
                RETURN;
            END IF;
            IF rule = 'paths_exclude' AND visibility ? 'paths' THEN
                notes := notes || 'its paths_exclude was never read beside its paths and is dropped'::text;
                CONTINUE;
            END IF;
            IF rule LIKE 'paths%' THEN
                -- An address has these encoded, and the rule was compared with it
                -- as it stood.
                FOR unmet IN SELECT p FROM jsonb_array_elements_text(given) p
                             WHERE p ~ '[^\x21-\x7E]' LOOP
                    notes := notes || format('its %s rule %s matched no page, since an address has such a character encoded, and is dropped', rule, unmet);
                END LOOP;
                -- `/a%2Fb` was not `/a/b`, and decoded it is.
                FOR unmet IN SELECT p FROM jsonb_array_elements_text(given) p
                             WHERE p !~ '[^\x21-\x7E]'
                               AND p ~* '%(2[1467-9a-f]|3[0-9abd]|4[0-9a-f]|5[0-9abdf]|6[1-9a-f]|7[0-9ae])' LOOP
                    notes := notes || format('its %s rule %s has a character encoded that an address may hold as it is, and now matches both', rule, unmet);
                END LOOP;
            END IF;
            SELECT COALESCE(array_agg(one.text ORDER BY one.at), '{}') INTO texts
            FROM (SELECT read.text, min(read.at) AS at
                  FROM (SELECT CASE WHEN rule LIKE 'paths%' THEN tile_move_pattern(e.text)
                                    ELSE e.text END AS text, e.at
                        FROM jsonb_array_elements_text(given) WITH ORDINALITY AS e(text, at)
                        -- An empty path rule matched no page.
                        WHERE rule NOT LIKE 'paths%' OR (e.text <> '' AND e.text !~ '[^\x21-\x7E]')) read
                  GROUP BY read.text) one;
            IF rule LIKE 'paths%' AND cardinality(texts) > 100 THEN
                stop := format('its %s are %s, and a placement holds at most 100', rule, cardinality(texts));
                RETURN;
            END IF;
            IF rule LIKE 'paths%' AND EXISTS (SELECT 1 FROM unnest(texts) t WHERE octet_length(t) > 255) THEN
                stop := format('one of its %s is longer than 255 bytes', rule);
                RETURN;
            END IF;
            IF cardinality(texts) > 0 THEN
                conditions := conditions || jsonb_build_object(rule, to_jsonb(texts));
            ELSIF rule IN ('roles', 'paths') THEN
                hidden := TRUE;
                notes := notes || format('its list of %s let it on no page: it is kept and not shown', rule);
            END IF;
        ELSE
            notes := notes || format('its visibility has an unknown rule, %s, which is dropped', rule);
        END IF;
    END LOOP;
END;
$$;

-- Whether a gather's row choice reads as one (`gather::RowChoice`).
CREATE FUNCTION tile_move_is_row(v JSONB) RETURNS BOOLEAN
LANGUAGE sql IMMUTABLE AS $$
    SELECT jsonb_typeof(v) = 'object'
       AND COALESCE(jsonb_typeof(v->'lens'), 'null') IN ('null', 'string')
       AND COALESCE(jsonb_typeof(v->'card_link'), 'boolean') = 'boolean'
       AND CASE COALESCE(jsonb_typeof(v->'first'), 'null')
               WHEN 'null' THEN TRUE
               WHEN 'object' THEN COALESCE(jsonb_typeof(v->'first'->'lens') = 'string'
                    AND v->'first'->>'count' ~ '^[0-9]{1,10}$'
                    AND jsonb_typeof(v->'first'->'count') = 'number'
                    AND (v->'first'->>'count')::bigint <= 4294967295, FALSE)
               ELSE FALSE END
       AND CASE COALESCE(jsonb_typeof(v->'fields'), 'null')
               WHEN 'null' THEN TRUE
               WHEN 'array' THEN NOT EXISTS (
                    SELECT 1 FROM jsonb_array_elements(v->'fields') f
                    WHERE jsonb_typeof(f) <> 'object'
                       OR COALESCE(jsonb_typeof(f->'field'), '') <> 'string'
                       OR COALESCE(jsonb_typeof(f->'look'), 'null') NOT IN ('null', 'string')
                       OR COALESCE(jsonb_typeof(f->'label'), 'null') NOT IN ('null', 'string')
                       OR COALESCE(jsonb_typeof(f->'settings'), 'object') <> 'object')
               ELSE FALSE END
$$;

-- Whether `v` is a whole number from `lowest` to `highest`.
CREATE FUNCTION tile_move_is_whole(v JSONB, lowest BIGINT, highest BIGINT) RETURNS BOOLEAN
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE WHEN jsonb_typeof(v) = 'number' AND v::text ~ '^[0-9]{1,18}$'
                THEN v::text::bigint BETWEEN lowest AND highest ELSE FALSE END
$$;

-- A tile's type and settings as an item's type and fields
-- (`content::tile_kind`). A value its renderer refused becomes what the renderer
-- drew for it: its default, or, `hidden`, nothing.
CREATE FUNCTION tile_move_fields(
    tile_type TEXT, config JSONB,
    OUT item_type TEXT, OUT fields JSONB, OUT hidden BOOLEAN, OUT notes TEXT[]
) LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    wanted TEXT[];
    key TEXT;
    value JSONB;
    body JSONB;
    is_text BOOLEAN;
    is_read BOOLEAN;
BEGIN
    fields := '{}';
    hidden := FALSE;
    notes := '{}';
    item_type := CASE tile_type WHEN 'custom_html' THEN 'basic' ELSE tile_type END;
    wanted := CASE tile_type
        WHEN 'custom_html' THEN ARRAY['body', 'format']
        WHEN 'menu' THEN ARRAY['menu_name', 'display']
        WHEN 'gather_query' THEN ARRAY['query_id', 'items', 'route_args', 'hide_title_when_empty',
                                       'spread', 'row', 'offset']
        WHEN 'language_switcher' THEN ARRAY['languages']
        WHEN 'search_form' THEN ARRAY['label', 'placeholder']
        WHEN 'section_menu' THEN ARRAY['max_level', 'min_sections']
        WHEN 'user_login' THEN '{}'::TEXT[]
        WHEN 'chat' THEN '{}'::TEXT[]
    END;
    IF wanted IS NULL THEN
        item_type := 'basic';
        wanted := ARRAY['body', 'format'];
        hidden := TRUE;
        notes := notes || format('nothing draws a tile of the type %s: it is kept as a text and not shown', tile_type);
    END IF;
    IF jsonb_typeof(config) IS DISTINCT FROM 'object' THEN
        notes := notes || 'its settings are no object and are dropped'::text;
        RETURN;
    END IF;
    FOR key, value IN SELECT * FROM jsonb_each(config) LOOP
        CONTINUE WHEN jsonb_typeof(value) = 'null';
        IF key <> 'title_heading' AND key <> ALL (wanted) THEN
            notes := notes || format('its setting %s is unknown and is dropped', key);
            CONTINUE;
        END IF;
        is_text := jsonb_typeof(value) = 'string';
        is_read := CASE
            WHEN key = 'title_heading' THEN is_text AND value #>> '{}' IN ('', 'h2', 'h3', 'h4', 'none')
            WHEN key = 'display' THEN is_text AND value #>> '{}' IN (
                '', 'main_nav', 'footer_nav', 'social_nav', 'legal_nav', 'utility_nav', 'account_nav',
                'docs_tree', 'docs_pager', 'page_contents')
            WHEN key IN ('route_args', 'hide_title_when_empty') THEN jsonb_typeof(value) = 'boolean'
            WHEN key = 'languages' THEN jsonb_typeof(value) = 'array' AND NOT EXISTS (
                SELECT 1 FROM jsonb_array_elements(value) code
                WHERE jsonb_typeof(code) <> 'string' OR length(code #>> '{}') > 12
                   OR code #>> '{}' !~ '^(x(-[A-Za-z0-9]{1,8})+|[a-z]{2,3}(-[A-Za-z0-9]{1,8})*)$')
            WHEN key = 'items' THEN tile_move_is_whole(value, 1, 50)
            WHEN key = 'offset' THEN tile_move_is_whole(value, 0, 4294967295)
            WHEN key = 'max_level' THEN tile_move_is_whole(value, 2, 3)
            WHEN key = 'min_sections' THEN tile_move_is_whole(value, 1, 50)
            WHEN key = 'spread' THEN jsonb_typeof(value) = 'object'
                AND COALESCE(jsonb_typeof(value->'name'), '') = 'string'
            WHEN key = 'row' THEN tile_move_is_row(value)
            ELSE is_text
        END;
        IF is_read THEN
            IF key IN ('body', 'format') THEN
                body := COALESCE(body, '{"value": ""}')
                    || jsonb_build_object(CASE key WHEN 'body' THEN 'value' ELSE key END, value);
            ELSE
                fields := fields || jsonb_build_object(
                    CASE key WHEN 'menu_name' THEN 'menu' WHEN 'query_id' THEN 'gather'
                             WHEN 'label' THEN 'search_label'
                             WHEN 'placeholder' THEN 'search_placeholder' ELSE key END,
                    CASE WHEN key IN ('spread', 'row') THEN to_jsonb(value::text) ELSE value END);
            END IF;
        ELSIF key IN ('items', 'offset', 'spread', 'row', 'max_level', 'min_sections') THEN
            hidden := TRUE;
            notes := notes || format('its setting %s could not be read, so no page showed it: the setting is dropped and the tile is not shown', key);
        ELSE
            notes := notes || format('its setting %s could not be read and is dropped, which draws it as it was drawn', key);
        END IF;
    END LOOP;
    IF body IS NOT NULL THEN
        fields := fields || jsonb_build_object('body', body);
    END IF;
END;
$$;

-- ---------------------------------------------------------------------------
-- What each tile becomes
-- ---------------------------------------------------------------------------

CREATE TABLE tile_move (
    id           UUID PRIMARY KEY,
    tenant_id    UUID NOT NULL,
    machine_name VARCHAR(128) NOT NULL,
    item_type    TEXT NOT NULL,
    fields       JSONB NOT NULL,
    status       SMALLINT NOT NULL,
    conditions   JSONB NOT NULL,
    -- Whether the name is the tile's for good.
    named        BOOLEAN NOT NULL,
    notes        TEXT[] NOT NULL,
    stop         TEXT
);

INSERT INTO tile_move
SELECT t.id, t.tenant_id, t.machine_name, f.item_type, f.fields,
       (t.status = 1 AND live.here AND NOT f.hidden AND NOT COALESCE(c.hidden, FALSE))::int,
       COALESCE(c.conditions, '{}'), live.here AND t.nth = 1, f.notes || COALESCE(c.notes, '{}'), c.stop
FROM (SELECT *, row_number() OVER (PARTITION BY tenant_id, stage_id, machine_name
                                   ORDER BY (status = 1) DESC, created, id) AS nth FROM tile) t
CROSS JOIN LATERAL (SELECT t.stage_id = '0193a5a0-0000-7000-8000-000000000001' AS here) live
CROSS JOIN LATERAL tile_move_fields(t.tile_type, t.config) f
CROSS JOIN LATERAL tile_move_conditions(t.visibility) c;

-- The names are looked up one by one below.
CREATE INDEX ON tile_move (tenant_id, machine_name);

DO $$
DECLARE
    n BIGINT;
    listed TEXT;
    one RECORD;
    chosen TEXT;
    suffix TEXT;
    again INT;
BEGIN
    UPDATE tile_move m SET stop = 'an item has the id of the tile already'
    WHERE EXISTS (SELECT 1 FROM item i WHERE i.id = m.id);
    UPDATE tile_move m SET stop = 'a placement has the id of the tile already'
    WHERE EXISTS (SELECT 1 FROM tile_placement p WHERE p.id = m.id);
    UPDATE tile_move m SET stop = 'a placement of its site has its name already'
    WHERE m.named AND EXISTS (SELECT 1 FROM tile_placement p
                              WHERE p.tenant_id = m.tenant_id AND p.machine_name = m.machine_name);
    UPDATE tile_move m SET stop = format('there is no tile type %s for it to be', m.item_type)
    WHERE NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = m.item_type AND t.kind = 'tile');

    SELECT count(*), string_agg(format('%s (%s) of the site %s: %s', s.machine_name, s.id, s.site, s.stop),
                                '; ' ORDER BY s.site, s.machine_name) FILTER (WHERE s.at <= 20)
    INTO n, listed
    FROM (SELECT m.*, b.machine_name AS site,
                 row_number() OVER (ORDER BY b.machine_name, m.machine_name) AS at
          FROM tile_move m JOIN tenant b ON b.id = m.tenant_id WHERE m.stop IS NOT NULL) s;
    IF n > 0 THEN
        RAISE EXCEPTION '% tile(s) cannot become items: %', n, listed
            USING HINT = 'Nothing was changed. Change or delete each of these tiles with the release before this one (UPGRADING.md), and start the upgrade again.';
    END IF;

    -- A tile on another stage was on no page. It becomes one that is not shown,
    -- under a name no other tile of its site has. So does the name of a live
    -- tile an earlier one of its site has: nothing kept two from sharing one.
    FOR one IN
        SELECT m.id, m.tenant_id, m.machine_name,
               CASE WHEN t.stage_id <> '0193a5a0-0000-7000-8000-000000000001'
                    THEN COALESCE(s.label, t.stage_id::text) END AS stage
        FROM tile_move m JOIN tile t ON t.id = m.id LEFT JOIN category_tag s ON s.id = t.stage_id
        WHERE NOT m.named ORDER BY m.tenant_id, t.stage_id <> '0193a5a0-0000-7000-8000-000000000001', m.machine_name, m.id
    LOOP
        chosen := one.machine_name;
        again := 1;
        WHILE EXISTS (SELECT 1 FROM tile_move o
                      WHERE o.tenant_id = one.tenant_id AND o.machine_name = chosen AND o.named)
           OR EXISTS (SELECT 1 FROM tile_placement p
                      WHERE p.tenant_id = one.tenant_id AND p.machine_name = chosen) LOOP
            again := again + 1;
            suffix := '_' || again;
            chosen := left(one.machine_name, 128 - length(suffix)) || suffix;
        END LOOP;
        UPDATE tile_move SET named = TRUE, machine_name = chosen,
            notes = notes || CASE
                WHEN one.stage IS NULL THEN format('another tile of its site has its name: it is %s now, and so are its HTML id, its CSS class and its own template', chosen)
                WHEN chosen <> one.machine_name THEN format('it was on the stage %s, which showed it on no page: it is kept and not shown, as %s, since another tile has its name', one.stage, chosen)
                ELSE format('it was on the stage %s, which showed it on no page: it is kept and not shown', one.stage) END
        WHERE id = one.id;
    END LOOP;

    FOR one IN
        SELECT t.machine_name, t.id, b.machine_name AS site, note.text
        FROM tile_move m JOIN tile t ON t.id = m.id JOIN tenant b ON b.id = m.tenant_id
        CROSS JOIN LATERAL unnest(m.notes) WITH ORDINALITY AS note(text, at)
        ORDER BY b.machine_name, t.machine_name, t.id, note.at
    LOOP
        RAISE WARNING 'the tile % (%) of the site %: %', one.machine_name, one.id, one.site, one.text;
    END LOOP;
END
$$;

DROP FUNCTION tile_move_fields(TEXT, JSONB);
DROP FUNCTION tile_move_is_row(JSONB);
DROP FUNCTION tile_move_is_whole(JSONB, BIGINT, BIGINT);
DROP FUNCTION tile_move_conditions(JSONB);
DROP FUNCTION tile_move_pattern(TEXT);
DROP FUNCTION tile_move_decoded(TEXT);

ANALYZE tile_move;

-- ---------------------------------------------------------------------------
-- Nothing is written to the table any more
-- ---------------------------------------------------------------------------

CREATE FUNCTION tile_moved() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'tiles are items: "tile" is only read (% refused)', TG_OP
        USING HINT = 'Finish the upgrade: see UPGRADING.md.';
END;
$$;
CREATE TRIGGER tile_moved BEFORE INSERT OR UPDATE OR DELETE ON tile
    FOR EACH STATEMENT EXECUTE FUNCTION tile_moved();

-- ---------------------------------------------------------------------------
-- What the table's menu tiles had
-- ---------------------------------------------------------------------------

-- As `menu_tile_has_a_menu` did (20261231144623_menu_records.sql): the menu a
-- tile shows is there to be filled. A name no menu could have is left alone.
CREATE FUNCTION tile_item_has_a_menu() RETURNS TRIGGER AS $$
DECLARE
    menu_name CONSTANT TEXT := COALESCE(NULLIF(NEW.fields->>'menu', ''), 'main');
BEGIN
    IF length(menu_name) <= 64
       AND COALESCE(jsonb_typeof(NEW.fields->'menu'), 'null') IN ('string', 'null')
       AND EXISTS (SELECT 1 FROM item_type t
                   WHERE t.type = NEW.type AND t.settings->'tile'->>'renderer' = 'menu') THEN
        PERFORM keep_menu(NEW.tenant_id, menu_name);
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER item_tile_menu
    AFTER INSERT OR UPDATE OF type, fields, tenant_id ON item
    FOR EACH ROW WHEN (NEW.kind = 6) EXECUTE FUNCTION tile_item_has_a_menu();

-- A site's tiles go with it, as the rows of `tile` did
-- (20261231074522_site_rows_go_with_the_site.sql): every site is made with some.
CREATE FUNCTION tenant_tiles_deleted() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM item WHERE tenant_id = OLD.id AND kind = 6;
    RETURN OLD;
END;
$$;
CREATE TRIGGER tenant_tiles_deleted BEFORE DELETE ON tenant
    FOR EACH ROW EXECUTE FUNCTION tenant_tiles_deleted();

-- `seed_site_main_menu` as `20261231170509` made it, but for the tile, which is
-- an item and its placement.
CREATE OR REPLACE FUNCTION seed_site_main_menu(site UUID) RETURNS BOOLEAN AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    at CONSTANT BIGINT := EXTRACT(EPOCH FROM NOW())::BIGINT;
    tile_name CONSTANT TEXT := 'main_menu';
    tile_id CONSTANT UUID := md5(site::text || ':main_menu')::uuid;
    language_id TEXT;
    link RECORD;
    translated TEXT;
    tile_label TEXT := 'Main menu';
    posts BOOLEAN;
BEGIN
    IF EXISTS (SELECT 1 FROM menu_link WHERE tenant_id = site AND menu_name = 'main') THEN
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
        INSERT INTO menu_link (id, menu_name, path, title, weight, hidden, plugin, stage_id,
                               created, changed, tenant_id)
        VALUES (md5(site::text || ':main_menu:' || link.path)::uuid, 'main', link.path,
                left(COALESCE(translated, link.title), 255), link.weight, FALSE, 'core', live,
                at, at, site)
        ON CONFLICT DO NOTHING;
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
-- The move
-- ---------------------------------------------------------------------------

-- Walks the plan by id, `batch` tiles at a time, and commits after each batch.
-- No position is kept: an interrupted move, started again, passes over what is
-- done.
CREATE PROCEDURE tiles_into_items(batch INT)
LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    nobody CONSTANT UUID := '00000000-0000-0000-0000-000000000000';
    site_language TEXT := COALESCE((SELECT id FROM language WHERE is_default), 'en');
    done UUID;
    ids UUID[];
BEGIN
    LOOP
        SELECT array_agg(b.id ORDER BY b.id) INTO ids
        FROM (SELECT id FROM tile_move WHERE done IS NULL OR id > done ORDER BY id LIMIT batch) b;
        EXIT WHEN ids IS NULL;
        done := ids[cardinality(ids)];
        SELECT array_agg(m.id) INTO ids FROM unnest(ids) AS m(id)
        WHERE NOT EXISTS (SELECT 1 FROM tile_placement p WHERE p.id = m.id);
        IF ids IS NOT NULL THEN
            INSERT INTO item (id, type, title, author_id, status, created, changed, promote, sticky,
                              fields, stage_id, language, item_group_id, tenant_id)
            SELECT m.id, m.item_type, t.label, nobody, 1, t.created, t.changed, 0, 0,
                   m.fields, live, site_language, m.id, m.tenant_id
            FROM tile_move m JOIN tile t ON t.id = m.id WHERE m.id = ANY(ids);
            -- One revision each: what the tile is, since it last changed.
            WITH made AS (
                INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created,
                                           log, tenant_id)
                SELECT gen_random_uuid(), i.id, i.author_id, i.title, i.status, i.fields, i.changed,
                       'Initial revision', i.tenant_id
                FROM item i WHERE i.id = ANY(ids)
                RETURNING id, item_id
            )
            UPDATE item i SET current_revision_id = made.id FROM made WHERE i.id = made.item_id;
            INSERT INTO tile_placement (id, tenant_id, machine_name, tile_id, region, weight, status,
                                        conditions)
            SELECT m.id, m.tenant_id, m.machine_name, m.id, t.region, t.weight, m.status, m.conditions
            FROM tile_move m JOIN tile t ON t.id = m.id WHERE m.id = ANY(ids);
            -- The media items whose files a tile's text embeds, as
            -- `content::references` finds them. None is a public use: a tile is
            -- no content.
            INSERT INTO item_reference (target_id, source_id, field, stage_id,
                                        source_live_published, tenant_id)
            SELECT DISTINCT media.id, i.id, held.key, live, TRUE, i.tenant_id
            FROM item i
            CROSS JOIN LATERAL jsonb_each(i.fields) AS held
            CROSS JOIN LATERAL jsonb_path_query(held.value, 'strict $.**') AS s
            CROSS JOIN LATERAL regexp_matches(s #>> '{}', '(?:local://|/files/)([A-Za-z0-9/_.~-]+)', 'g') AS path
            JOIN file_managed f ON f.tenant_id = i.tenant_id
                AND (f.uri = 'local://' || path[1] OR f.public_path = '/files/' || path[1])
            JOIN item media ON media.id = f.media_id AND media.tenant_id = i.tenant_id
            WHERE i.id = ANY(ids) AND i.fields::text ~ 'local://|/files/'
              AND jsonb_typeof(s) = 'string'
              AND left(path[1], 1) <> '/' AND strpos(path[1], '..') = 0
            ON CONFLICT DO NOTHING;
        END IF;
        COMMIT;
    END LOOP;
END;
$$;
