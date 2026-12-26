-- BG100: a menu is a record.
--
-- Until now a menu was only a name its links shared. Every menu in use, by a link
-- or by a tile that shows it, gets a row here, one per site and name, whatever
-- stage they are on; the links
-- stay in `menu_link` and none is changed. The shape is the one "Menu links"
-- of `docs/design/media-tiles-menus-as-items.md` gives; nothing else of that
-- design is made here. A row goes with its site, as its links do.
CREATE TABLE IF NOT EXISTS menu (
    tenant_id UUID NOT NULL DEFAULT '0193a5a0-0001-7000-8000-000000000001'
        REFERENCES tenant(id) ON DELETE CASCADE,
    name VARCHAR(64) NOT NULL,
    label VARCHAR(255) NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    max_depth INTEGER NOT NULL DEFAULT 9 CHECK (max_depth > 0),
    link_types TEXT[] NOT NULL DEFAULT '{}',
    settings JSONB NOT NULL DEFAULT '{}',
    PRIMARY KEY (tenant_id, name)
);

-- What a menu nobody named is called: its machine name, readable.
CREATE OR REPLACE FUNCTION menu_label_of(menu_name TEXT) RETURNS TEXT AS $$
    SELECT CASE WHEN menu_name = 'main' THEN 'Main navigation'
                WHEN btrim(translate(menu_name, '_-', '  ')) = '' THEN menu_name
                ELSE upper(left(btrim(translate(menu_name, '_-', '  ')), 1))
                     || substr(btrim(translate(menu_name, '_-', '  ')), 2) END
$$ LANGUAGE sql IMMUTABLE;


-- Give the menu `menu_name` of `site` its record when it has none, and hold the
-- record until the calling transaction ends: a menu is never deleted under a
-- link or a tile on its way in, and one deleted first is made again.
CREATE OR REPLACE FUNCTION keep_menu(site UUID, menu_name TEXT) RETURNS VOID AS $$
BEGIN
    LOOP
        INSERT INTO menu (tenant_id, name, label)
        VALUES (site, menu_name, menu_label_of(menu_name))
        ON CONFLICT (tenant_id, name) DO NOTHING;
        PERFORM 1 FROM menu m WHERE m.tenant_id = site AND m.name = menu_name FOR KEY SHARE;
        EXIT WHEN FOUND;
    END LOOP;
END;
$$ LANGUAGE plpgsql;

-- Whatever writes a link gives its menu a record: a new site's seed, a config
-- import, a plugin's own statement, and the previous release while it still
-- runs beside this one.
--
-- A link's address is checked in full where people and files write it
-- (`menu::link_path`). Here only a scheme that can run a script, or any other
-- the site does not take, is refused, so no plugin stores one either; and a
-- control character, which a browser drops from the middle of a scheme. A path
-- that is not changed is not checked, nor one an undo puts back
-- (`stage::undo`), so a link from before stays.
CREATE OR REPLACE FUNCTION menu_link_has_a_menu() RETURNS TRIGGER AS $$
BEGIN
    IF (TG_OP = 'INSERT' OR NEW.path IS DISTINCT FROM OLD.path)
       AND (NEW.path ~ '[[:cntrl:]]'
            OR (NEW.path ~* '^[[:space:]]*[a-z][a-z0-9+.-]*:'
                AND NEW.path !~* '^(https?|mailto):'))
       AND COALESCE(current_setting('trovato.restoring_menu_link', TRUE), '') <> 'on' THEN
        RAISE EXCEPTION 'a menu link may lead to a path of this site or to an http, https or mailto address'
            USING ERRCODE = 'check_violation';
    END IF;
    PERFORM keep_menu(NEW.tenant_id, NEW.menu_name);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER menu_link_menu
    AFTER INSERT OR UPDATE OF menu_name, path, tenant_id ON menu_link
    FOR EACH ROW EXECUTE FUNCTION menu_link_has_a_menu();

-- A tile that shows a menu does the same, so the menu it names is there to be
-- filled. A name no menu could have is left alone: that tile draws nothing.
CREATE OR REPLACE FUNCTION menu_tile_has_a_menu() RETURNS TRIGGER AS $$
DECLARE
    menu_name CONSTANT TEXT := COALESCE(NULLIF(NEW.config->>'menu_name', ''), 'main');
BEGIN
    IF NEW.tile_type = 'menu' AND length(menu_name) <= 64 THEN
        PERFORM keep_menu(NEW.tenant_id, menu_name);
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER tile_menu
    AFTER INSERT OR UPDATE OF tile_type, config, tenant_id ON tile
    FOR EACH ROW EXECUTE FUNCTION menu_tile_has_a_menu();

INSERT INTO menu (tenant_id, name, label)
SELECT DISTINCT tenant_id, menu_name, menu_label_of(menu_name)
FROM menu_link
UNION
SELECT DISTINCT tenant_id, name, menu_label_of(name)
FROM (SELECT tenant_id, COALESCE(NULLIF(config->>'menu_name', ''), 'main') AS name
      FROM tile WHERE tile_type = 'menu') shown
WHERE length(name) <= 64
ON CONFLICT (tenant_id, name) DO NOTHING;

-- The menus of a single site and of the network's own site are `administer
-- menus`' now, no longer `administer site`'s: every role there that opened
-- them still does. A hosted site's roles hold `administer site menus` and are
-- left alone.
INSERT INTO role_permissions (role_id, permission)
SELECT rp.role_id, 'administer menus'
FROM role_permissions rp
JOIN roles r ON r.id = rp.role_id
WHERE rp.permission = 'administer site'
  AND (r.tenant_id IS NULL OR r.tenant_id = '0193a5a0-0001-7000-8000-000000000001')
ON CONFLICT DO NOTHING;

-- No role of a hosted site may hold it: what `NETWORK_ONLY_PERMISSIONS`
-- (`models::role`) lists, said again for the functions that copy the network's
-- implicit roles to a new site.
CREATE OR REPLACE FUNCTION site_implicit_role_may_hold(permission text)
 RETURNS boolean
 LANGUAGE sql
 IMMUTABLE
AS $function$
    SELECT permission <> ALL (ARRAY[
        'administer site',
        'administer site configuration',
        'access site reports',
        'bypass maintenance mode',
        'administer content',
        'administer content types',
        'administer group types',
        'administer gathers',
        'administer menus',
        'administer text formats',
        'administer themes',
        'administer templates',
        'administer plugins',
        'administer access rules',
        'administer users',
        'access user profiles',
        'administer languages',
        'administer locale',
        'administer image styles',
        'administer oauth clients',
        'administer external login',
        'administer webhooks',
        'administer captcha',
        'administer seo',
        'use stages',
        'publish stages',
        'apply proposals',
        'clear caches',
        'run cron',
        'view timers',
        'administer timers',
        'configure ai',
        'view ai usage',
        'view audit log',
        'view pii'
    ])
    AND (
        permission NOT LIKE 'use %'
        OR permission LIKE 'use editorial transition %'
        OR permission = ANY (ARRAY[
            'use filtered_html',
            'use ai chat',
            'use ai assistant',
            'use ai embeddings',
            'use ai image generation',
            'use block editor',
            'use page builder'
        ])
    )
$function$;
