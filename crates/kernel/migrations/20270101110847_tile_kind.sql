-- Tiles are items (BG15 part 13): the kind and the eight tile types.
--
-- The kind `tile` is one row of the `item_kind` registry
-- (20261231003300_item_kinds.sql): code 6, not searchable, as media is
-- (20261231003600_media_kind.sql). A tile type is a network item type of kind
-- `tile` whose `settings.tile.renderer` names the kernel renderer that draws
-- it (`content::tile_kind`). Its fields hold what a row of `tile` keeps in its
-- `config` today, one field per key, so no stored tile loses a setting when it
-- moves (BG15 part 15):
--
--   type               renderer           fields
--   basic              text               body (TextLong, with its format)
--   menu               menu               menu, display
--   gather_query       gather             gather, items, route_args,
--                                         hide_title_when_empty, spread, row,
--                                         offset
--   language_switcher  language_switcher  languages
--   user_login         user_login         none of its own
--   search_form        search_form        search_label, search_placeholder
--   section_menu       section_menu       max_level, min_sections
--   chat               chat               none of its own
--
-- Every type also has `title_heading`, the heading the tile's title is drawn
-- in. `has_page` is off: a tile is drawn in a region, and has no page.
--
-- A type of one of these names that already exists with another kind stops
-- the migration with a message naming it: it is never converted. One already
-- of kind `tile` is left as it is.
--
-- Nothing creates a tile item yet but `ItemService` and `trovato generate
-- --tiles`; pages still draw from `tile`.
--
-- Compatible: a new kind row and new type rows, which the previous release
-- lists nowhere (every listing it runs reads `kind = 0` or names its type),
-- and a type of kind `tile`, which the previous release cannot make, giving no
-- grant.

INSERT INTO item_kind (name, code, searchable) VALUES ('tile', 6, false)
ON CONFLICT (name) DO NOTHING;

-- Making a type gives the `system` role `create <type> content`
-- (20270101031612_translation_items.sql). No such grant makes a tile: a tile
-- item is made by who may open the tile screens (`access::tile`), so a type of
-- kind `tile` gives none, as one of kind `comment`, `menu_link` or
-- `translation` gives none.
CREATE OR REPLACE FUNCTION item_type_grant_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind NOT IN ('comment', 'menu_link', 'translation', 'tile') THEN
        PERFORM grant_system_create(NEW.type);
    END IF;
    RETURN NULL;
END;
$$;

DO $$
DECLARE
    taken RECORD;
BEGIN
    FOR taken IN
        SELECT t.type, 'a network type of kind ' || t.kind AS what FROM item_type t
        WHERE t.type IN ('basic', 'menu', 'gather_query', 'language_switcher',
                         'user_login', 'search_form', 'section_menu', 'chat')
          AND t.kind <> 'tile'
        UNION ALL
        SELECT DISTINCT s.type, 'a site''s own type' FROM site_item_type s
        WHERE s.type IN ('basic', 'menu', 'gather_query', 'language_switcher',
                         'user_login', 'search_form', 'section_menu', 'chat')
    LOOP
        RAISE EXCEPTION 'the tile type % cannot be installed: an item type of that name already exists (%); rename it and run the migrations again',
            taken.type, taken.what;
    END LOOP;
END
$$;

WITH field AS (
    SELECT * FROM (VALUES
        ('title_heading', '{"field_name": "title_heading", "field_type": "List", "label": "Title heading", "required": false, "cardinality": 1, "settings": {"allowed_values": [{"key": "h2", "label": "Heading level 2"}, {"key": "h3", "label": "Heading level 3"}, {"key": "h4", "label": "Heading level 4"}, {"key": "none", "label": "No title"}]}}'::jsonb),
        ('body', '{"field_name": "body", "field_type": "TextLong", "label": "Body", "required": false, "cardinality": 1, "settings": {"tile_value": "text_format"}}'::jsonb),
        ('menu', '{"field_name": "menu", "field_type": {"Text": {"max_length": 128}}, "label": "Menu", "required": false, "cardinality": 1, "settings": {"tile_value": "machine_name"}}'::jsonb),
        ('display', '{"field_name": "display", "field_type": "List", "label": "Display", "required": false, "cardinality": 1, "settings": {"allowed_values": [{"key": "main_nav", "label": "Main navigation"}, {"key": "footer_nav", "label": "Footer navigation"}, {"key": "social_nav", "label": "Social links"}, {"key": "legal_nav", "label": "Legal links"}, {"key": "utility_nav", "label": "Utility links"}, {"key": "account_nav", "label": "Account links"}, {"key": "docs_tree", "label": "Documentation tree"}, {"key": "docs_pager", "label": "Documentation pager"}, {"key": "page_contents", "label": "On this page"}]}}'::jsonb),
        ('gather', '{"field_name": "gather", "field_type": {"Text": {"max_length": 128}}, "label": "Gather", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('items', '{"field_name": "items", "field_type": "Integer", "label": "Number of items", "required": false, "cardinality": 1, "settings": {"constraints": {"min": 1, "max": 50}}}'::jsonb),
        ('route_args', '{"field_name": "route_args", "field_type": "Boolean", "label": "Use the page''s route arguments", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('hide_title_when_empty', '{"field_name": "hide_title_when_empty", "field_type": "Boolean", "label": "Hide the title when empty", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('spread', '{"field_name": "spread", "field_type": {"Text": {"max_length": null}}, "label": "Spread", "required": false, "cardinality": 1, "settings": {"tile_value": "spread"}}'::jsonb),
        ('row', '{"field_name": "row", "field_type": {"Text": {"max_length": null}}, "label": "Row", "required": false, "cardinality": 1, "settings": {"tile_value": "row"}}'::jsonb),
        ('offset', '{"field_name": "offset", "field_type": "Integer", "label": "Rows skipped", "required": false, "cardinality": 1, "settings": {"constraints": {"min": 0, "max": 4294967295}}}'::jsonb),
        ('languages', '{"field_name": "languages", "field_type": {"Text": {"max_length": 32}}, "label": "Languages", "required": false, "cardinality": -1, "settings": {"tile_value": "language_code"}}'::jsonb),
        ('search_label', '{"field_name": "search_label", "field_type": {"Text": {"max_length": null}}, "label": "Search field label", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('search_placeholder', '{"field_name": "search_placeholder", "field_type": {"Text": {"max_length": null}}, "label": "Search field placeholder", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('max_level', '{"field_name": "max_level", "field_type": "Integer", "label": "Deepest heading", "required": false, "cardinality": 1, "settings": {"constraints": {"min": 2, "max": 3}}}'::jsonb),
        ('min_sections', '{"field_name": "min_sections", "field_type": "Integer", "label": "Fewest sections", "required": false, "cardinality": 1, "settings": {"constraints": {"min": 1, "max": 50}}}'::jsonb)
    ) AS f(name, def)
),
tile_type AS (
    SELECT * FROM (VALUES
        ('basic', 'Basic', 'A text, through its text format.', 'text',
         ARRAY['body', 'title_heading']),
        ('menu', 'Menu', 'The links of one of the site''s menus.', 'menu',
         ARRAY['menu', 'display', 'title_heading']),
        ('gather_query', 'Gather', 'The first rows of a gather.', 'gather',
         ARRAY['gather', 'items', 'route_args', 'hide_title_when_empty', 'spread', 'row', 'offset', 'title_heading']),
        ('language_switcher', 'Language switcher', 'Links to this page in the site''s other languages.', 'language_switcher',
         ARRAY['languages', 'title_heading']),
        ('user_login', 'User login', 'The sign in form, for a visitor who is not signed in.', 'user_login',
         ARRAY['title_heading']),
        ('search_form', 'Search form', 'A search box.', 'search_form',
         ARRAY['search_label', 'search_placeholder', 'title_heading']),
        ('section_menu', 'Section menu', 'The sections of the page it is drawn on.', 'section_menu',
         ARRAY['max_level', 'min_sections', 'title_heading']),
        ('chat', 'Chat', 'The visitor chat.', 'chat',
         ARRAY['title_heading'])
    ) AS t(type, label, description, renderer, fields)
)
INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind)
SELECT t.type, t.label, t.description, TRUE, 'Title', 'core',
       jsonb_build_object(
           'has_page', false,
           'fields', (SELECT jsonb_agg(f.def ORDER BY n.ord)
                      FROM unnest(t.fields) WITH ORDINALITY AS n(name, ord)
                      JOIN field f ON f.name = n.name),
           'tile', jsonb_build_object('renderer', t.renderer)
       ),
       'tile'
FROM tile_type t
ON CONFLICT (type) DO NOTHING;
