-- BG79: every site has its own main menu.
--
-- `seed_site_main_menu(site)` gives a site with no link in a `main` menu, on
-- any stage, the one every site starts with: Home, and the posts' page where
-- the site runs `trovato_blog`, drawn by a `menu` tile in the `navigation`
-- region. It answers whether it did. `trovato site create` calls it for a new
-- site and a server of a hosted network once for the main site
-- (`services::site_menu`); this migration calls it for every site there
-- already is.
--
-- The default tenant is left out here: it is a hosted network's main site or a
-- single site, which SQL cannot tell apart, and a single site is given nothing.
CREATE OR REPLACE FUNCTION seed_site_main_menu(site UUID) RETURNS BOOLEAN AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    at CONSTANT BIGINT := EXTRACT(EPOCH FROM NOW())::BIGINT;
    tile_name CONSTANT TEXT := 'main_menu';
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
        SELECT 1 FROM tile
        WHERE tenant_id = site AND stage_id = live AND status = 1 AND tile_type = 'menu'
          AND COALESCE(config->>'menu_name', 'main') = 'main'
          AND COALESCE(config->>'display', '') = ''
    ) THEN
        IF EXISTS (SELECT 1 FROM tile
                   WHERE tenant_id = site AND stage_id = live AND machine_name = tile_name) THEN
            RETURN TRUE;
        END IF;
        IF language_id IS NOT NULL THEN
            translated := NULL;
            EXECUTE 'SELECT translation FROM locale_string '
                    'WHERE source = $1 AND language = $2 AND context = '''' AND translation <> '''''
                INTO translated USING tile_label, language_id;
            tile_label := left(COALESCE(translated, tile_label), 255);
        END IF;
        INSERT INTO tile (id, machine_name, label, region, tile_type, config, visibility, weight,
                          status, plugin, stage_id, created, changed, tenant_id)
        VALUES (md5(site::text || ':main_menu')::uuid, tile_name, tile_label, 'navigation', 'menu',
                '{"menu_name": "main"}', '{}', 0, 1, 'core', live, at, at, site);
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

DO $$
DECLARE
    seeded BIGINT;
BEGIN
    SELECT COUNT(*) FILTER (WHERE seed_site_main_menu(id)) INTO seeded
    FROM tenant
    WHERE id <> '0193a5a0-0001-7000-8000-000000000001';
    RAISE NOTICE 'gave % site(s) a main menu', seeded;
END;
$$;
