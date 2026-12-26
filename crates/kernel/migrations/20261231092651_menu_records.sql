-- BG100: a menu is a record.
--
-- Until now a menu was only a name its links shared. Every menu in use gets a
-- row here, one per site and name, whatever stage its links are on; the links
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

-- Whatever writes a link to a menu with no record gives the menu one: a new
-- site's seed, a config import, a plugin's own statement, and the previous
-- release while it still runs beside this one.
--
-- A link's address is checked in full where people and files write it
-- (`menu::link_path`). Here only a scheme that can run a script, or any other
-- the site does not take, is refused, so no plugin stores one either. A path
-- that is not changed is not checked: a link from before stays.
CREATE OR REPLACE FUNCTION menu_link_has_a_menu() RETURNS TRIGGER AS $$
BEGIN
    IF (TG_OP = 'INSERT' OR NEW.path IS DISTINCT FROM OLD.path)
       AND NEW.path ~* '^[[:space:][:cntrl:]]*[a-z][a-z0-9+.-]*:'
       AND NEW.path !~* '^(https?|mailto):' THEN
        RAISE EXCEPTION 'a menu link may lead to a path of this site or to an http, https or mailto address'
            USING ERRCODE = 'check_violation';
    END IF;
    -- The lock keeps the record until this link is committed, so a menu is
    -- never deleted under a link on its way in; one deleted first is made
    -- again.
    LOOP
        INSERT INTO menu (tenant_id, name, label)
        VALUES (NEW.tenant_id, NEW.menu_name, menu_label_of(NEW.menu_name))
        ON CONFLICT (tenant_id, name) DO NOTHING;
        PERFORM 1 FROM menu
        WHERE tenant_id = NEW.tenant_id AND name = NEW.menu_name
        FOR KEY SHARE;
        EXIT WHEN FOUND;
    END LOOP;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER menu_link_menu
    AFTER INSERT OR UPDATE OF menu_name, path, tenant_id ON menu_link
    FOR EACH ROW EXECUTE FUNCTION menu_link_has_a_menu();

INSERT INTO menu (tenant_id, name, label)
SELECT DISTINCT tenant_id, menu_name, menu_label_of(menu_name)
FROM menu_link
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
