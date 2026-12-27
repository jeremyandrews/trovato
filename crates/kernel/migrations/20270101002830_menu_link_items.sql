-- Menu links as items (BG15 part 18): the kind, where a link is, and the type.
--
-- A link in a menu is an item of kind `menu_link` (code 7, not searchable):
-- its title is the link's text, its `link` field where it leads, its `parent`
-- the link it is under. One column says which menu it is in:
--
--   `menu_name`: a menu of the item's site (`menu.name`), NULL for every other
--     kind. No foreign key: its checks would need a plain index on every row
--     of `item`. The triggers below keep it, by the partial index of the next
--     file.
--
-- Nothing makes such an item but `ItemService::create_menu_link` and `trovato
-- generate`, and nothing draws one yet: menus are still rows of `menu_link`.
--
-- Compatible: a new row, a nullable column with no default, a type the
-- previous release has no items of, and a check no row of it breaks.
-- trovato:contract 0.107.0: `item_menu_of_kind` refuses a menu on anything but a menu link, and a menu link without one; the previous release writes no `menu_name` and has no item of the kind, and names the constraint in no `ON CONFLICT`

-- A type that has the name already is somebody's own, and is never converted.
DO $$
DECLARE
    taken TEXT;
BEGIN
    SELECT found.what INTO taken FROM (
        SELECT format('the item type "menu_link" ("%s", of kind %s)', label, kind) AS what
        FROM item_type WHERE type = 'menu_link' AND kind <> 'menu_link'
        UNION ALL
        SELECT format('the item type "menu_link" ("%s") of the site "%s"', s.label, t.machine_name)
        FROM site_item_type s JOIN tenant t ON t.id = s.tenant_id
        WHERE s.type = 'menu_link'
    ) AS found LIMIT 1;
    IF taken IS NOT NULL THEN
        RAISE EXCEPTION 'This upgrade adds an item type named "menu_link" for menu links, and % has that name. Rename or delete that type, then run the migrations again.', taken
            USING ERRCODE = 'unique_violation';
    END IF;
END;
$$;

INSERT INTO item_kind (name, code, searchable) VALUES ('menu_link', 7, false)
ON CONFLICT (name) DO NOTHING;

ALTER TABLE item ADD COLUMN menu_name VARCHAR(64);

ALTER TABLE item
    ADD CONSTRAINT item_menu_of_kind CHECK ((kind = 7) = (menu_name IS NOT NULL)) NOT VALID;

-- A menu link is only ever in a menu the site has, whatever writes it, and
-- the menu is held until the write commits: one is not deleted or renamed
-- under a link on its way in, and a link that comes after is refused.
CREATE OR REPLACE FUNCTION item_menu_is_there() RETURNS TRIGGER AS $$
BEGIN
    PERFORM 1 FROM menu m
    WHERE m.tenant_id = NEW.tenant_id AND m.name = NEW.menu_name FOR KEY SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the site has no menu %', NEW.menu_name
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER item_menu_is_there
    AFTER INSERT OR UPDATE OF menu_name, tenant_id ON item
    FOR EACH ROW WHEN (NEW.menu_name IS NOT NULL)
    EXECUTE FUNCTION item_menu_is_there();

-- A menu keeps its name while links are in it, of either kind. The update
-- holds the menu's row by the time this runs, so it waited for a link on its
-- way in and sees it. A delete is refused by `services::menu_edit`.
CREATE OR REPLACE FUNCTION menu_in_use_keeps_its_name() RETURNS TRIGGER AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM item
               WHERE tenant_id = OLD.tenant_id AND menu_name = OLD.name AND kind = 7)
       OR EXISTS (SELECT 1 FROM menu_link
                  WHERE tenant_id = OLD.tenant_id AND menu_name = OLD.name) THEN
        RAISE EXCEPTION 'the menu % has links, so it keeps its name', OLD.name
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER menu_in_use_keeps_its_name
    BEFORE UPDATE OF name, tenant_id ON menu
    FOR EACH ROW WHEN ((OLD.name, OLD.tenant_id) IS DISTINCT FROM (NEW.name, NEW.tenant_id))
    EXECUTE FUNCTION menu_in_use_keeps_its_name();

-- Making a type gives the `system` role `create <type> content`. No such grant
-- makes a comment or a menu link, so a type of either kind gives none.
CREATE OR REPLACE FUNCTION item_type_grant_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind NOT IN ('comment', 'menu_link') THEN
        PERFORM grant_system_create(NEW.type);
    END IF;
    RETURN NULL;
END;
$$;

-- The default link type. `has_page` is off: a link is drawn in its menu.
INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind)
VALUES ('menu_link', 'Menu link', 'A link in a menu.', TRUE, 'Link text', 'core',
        '{
           "has_page": false,
           "fields": [
             {"field_name": "link", "field_type": "Link", "label": "Link",
              "required": true, "cardinality": 1, "settings": {}},
             {"field_name": "parent", "field_type": {"RecordReference": "menu_link"},
              "label": "Parent link", "required": false, "cardinality": 1, "settings": {}},
             {"field_name": "weight", "field_type": "Integer", "label": "Weight",
              "required": false, "cardinality": 1, "settings": {}},
             {"field_name": "expanded", "field_type": "Boolean", "label": "Show as expanded",
              "required": false, "cardinality": 1, "settings": {}},
             {"field_name": "description", "field_type": {"Text": {"max_length": 255}},
              "label": "Description", "required": false, "cardinality": 1, "settings": {}}
           ]
         }'::jsonb,
        'menu_link')
ON CONFLICT (type) DO NOTHING;
