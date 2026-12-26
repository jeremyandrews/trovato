-- BG100: the standard menus are drawn by tiles.
--
-- Every site gets a tile for the three standard menus no page template has
-- drawn: `social`, `legal` and `utility`. An empty one draws nothing. `main`,
-- `footer` and `account` stay where the site's pages have them
-- (`services::standard_menus`): SQL cannot tell which template draws a site,
-- nor a single site from a hosted network's main site.

-- A record made for one of the standard menus is called what the screens call
-- it (`models::menu::STANDARD_MENUS`).
CREATE OR REPLACE FUNCTION menu_label_of(menu_name TEXT) RETURNS TEXT AS $$
    SELECT CASE WHEN menu_name = 'main' THEN 'Main navigation'
                WHEN menu_name = 'social' THEN 'Social links'
                WHEN btrim(translate(menu_name, '_-', '  ')) = '' THEN menu_name
                ELSE upper(left(btrim(translate(menu_name, '_-', '  ')), 1))
                     || substr(btrim(translate(menu_name, '_-', '  ')), 2) END
$$ LANGUAGE sql IMMUTABLE;

-- A menu a site already called `account` was in no page's account links, and
-- stays where that site shows it (`services::standard_menus::APART_KEY`).
INSERT INTO site_config (tenant_id, key, value, updated)
SELECT tenant_id, 'account_menu_apart', 'true', NOW() FROM menu WHERE name = 'account'
ON CONFLICT (tenant_id, key) DO NOTHING;

-- The menu named `user`, whose links the page template puts with the account
-- links, is the `account` menu now, where a site has none of that name. A
-- server of the previous release finds no `user` menu until it is replaced,
-- and draws the kernel's own account links alone.
CREATE TEMPORARY TABLE renamed_menu ON COMMIT DROP AS
SELECT tenant_id FROM menu u
WHERE name = 'user'
  AND NOT EXISTS (SELECT 1 FROM menu a WHERE a.tenant_id = u.tenant_id AND a.name = 'account');

INSERT INTO menu (tenant_id, name, label, description, max_depth, link_types, settings)
SELECT tenant_id, 'account',
       CASE WHEN label = menu_label_of('user') THEN menu_label_of('account') ELSE label END,
       description, max_depth, link_types, settings
FROM menu JOIN renamed_menu USING (tenant_id)
WHERE name = 'user';

UPDATE menu_link SET menu_name = 'account'
FROM renamed_menu r
WHERE menu_link.tenant_id = r.tenant_id AND menu_name = 'user';

UPDATE tile SET config = jsonb_set(config, '{menu_name}', '"account"')
FROM renamed_menu r
WHERE tile.tenant_id = r.tenant_id AND tile_type = 'menu' AND config->>'menu_name' = 'user';

DELETE FROM menu USING renamed_menu r
WHERE menu.tenant_id = r.tenant_id AND name = 'user';

-- A type offers its item form menus by name: a network's on every site, where
-- one that kept its `user` menu still needs that offered beside `account`, and
-- a site's own on that site.
UPDATE item_type
SET settings = jsonb_set(settings, '{menus}',
                         CASE WHEN EXISTS (SELECT 1 FROM menu WHERE name = 'user')
                              THEN (settings->'menus') - 'account'
                              ELSE (settings->'menus') - 'user' - 'account' END
                         || '["account"]'::jsonb)
WHERE jsonb_typeof(settings->'menus') = 'array' AND settings->'menus' ? 'user';

UPDATE site_item_type b
SET settings = jsonb_set(settings, '{menus}',
                         (settings->'menus') - 'user' - 'account' || '["account"]'::jsonb)
FROM renamed_menu r
WHERE b.tenant_id = r.tenant_id
  AND jsonb_typeof(settings->'menus') = 'array' AND settings->'menus' ? 'user';

-- The main menu a site was made with is a navigation bar, no longer a boxed
-- list with a title, unless its owner has moved it out of the navigation band.
UPDATE tile SET config = config || '{"display": "main_nav"}'
WHERE id = md5(tenant_id::text || ':main_menu')::uuid AND region = 'navigation'
  AND tile_type = 'menu' AND COALESCE(NULLIF(config->>'menu_name', ''), 'main') = 'main'
  AND COALESCE(config->>'display', '') = '';

-- `seed_site_main_menu` as `20261231084358` made it, but for the tile, which
-- is a navigation bar.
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
          AND COALESCE(config->>'display', '') IN ('', 'main_nav')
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
                '{"menu_name": "main", "display": "main_nav"}', '{}', 0, 1, 'core', live, at, at, site);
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

-- The three tiles, under the ids `theme::default_tiles` gives them. A site
-- with links in a menu of one of these names, or a tile that shows one, keeps
-- that menu as it has it. The site remembers what it was given, so nothing
-- gives it back.
WITH placed AS (
    INSERT INTO tile (id, machine_name, label, region, tile_type, config, visibility, weight,
                      status, plugin, stage_id, created, changed, tenant_id)
    SELECT md5(tenant.id::text || ':' || s.tile)::uuid, s.tile, s.label, s.region, 'menu',
           jsonb_build_object('menu_name', s.menu, 'display', s.display), '{}', s.weight, 1,
           'core', '0193a5a0-0000-7000-8000-000000000001', EXTRACT(EPOCH FROM NOW())::BIGINT,
           EXTRACT(EPOCH FROM NOW())::BIGINT, tenant.id
    FROM tenant
    CROSS JOIN (VALUES
        ('social', 'social_menu', 'Social links', 'footer', 10, 'social_nav'),
        ('legal', 'legal_menu', 'Legal', 'footer_bottom', 0, 'legal_nav'),
        ('utility', 'utility_menu', 'Utility', 'top_bar', 0, 'utility_nav')
    ) AS s (menu, tile, label, region, weight, display)
    WHERE NOT EXISTS (SELECT 1 FROM menu_link m
                      WHERE m.tenant_id = tenant.id AND m.menu_name = s.menu)
      AND NOT EXISTS (SELECT 1 FROM tile t
                      WHERE t.tenant_id = tenant.id
                        AND (t.machine_name = s.tile
                             OR (t.tile_type = 'menu' AND t.config->>'menu_name' = s.menu)))
    ON CONFLICT DO NOTHING
    RETURNING tenant_id, machine_name
), names AS (
    SELECT tenant_id, jsonb_agg(machine_name ORDER BY machine_name) AS given
    FROM placed GROUP BY tenant_id
)
INSERT INTO site_config (tenant_id, key, value, updated)
SELECT tenant_id, 'theme_tiles_placed', given, NOW() FROM names
ON CONFLICT (tenant_id, key) DO UPDATE
    SET value = site_config.value || EXCLUDED.value, updated = NOW();
