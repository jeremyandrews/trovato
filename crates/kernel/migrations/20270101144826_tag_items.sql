-- Tags as items (BG11 part 12): where a tag is, its tree, and the type.
--
-- A tag is an item of kind `tag` (code 2, registered by
-- 20261231003300_item_kinds.sql) in a category, which stays config:
--
--   `item.category_id`: the category the tag is in, NULL for every other
--     kind (`item_category_of_kind`). Every tag read starts from it. The
--     foreign key comes in a later file, once the index its cascade reads is
--     built.
--   `category.tag_type`: the type a category's tags are items of, `tag`
--     unless a site names a tag type of its own.
--   `item_tag_parent`: one row per tag and parent, written by every item
--     write in its own transaction from the tag's `parent` field
--     (`content::item_write::apply_row_effects`). An index of the field, not a
--     second source: it can be recomputed from the fields, though no command
--     does that yet. A row goes with either of its items. `tenant_id` is the
--     tag's site, as on the other tables the item writes keep.
--
-- `category_tag_hierarchy` is left as it is; the move of the tags (part 13)
-- moves its rows. Nothing writes a tag item but `ItemService`
-- (`content::tag_kind`) and the item writers that follow its row effects, and
-- no route calls it yet: tags are still rows of `category_tag`.
--
-- A type named `tag` that is not of kind `tag`, on the network or on a site,
-- stops this migration: its items would be read as tags. Rename it first.
--
-- Compatible: a nullable column with no default, a column with a constant
-- default, a new table, a type nothing lists, and a check on a column the
-- previous release never writes.
-- trovato:contract 0.107.0: `item_category_of_kind` refuses a category on an item of another kind than tag; the previous release never writes `item.category_id`, and names the constraint in no `ON CONFLICT`

DO $$
DECLARE
    found TEXT;
BEGIN
    SELECT kind INTO found FROM item_type WHERE type = 'tag' AND kind <> 'tag';
    IF found IS NOT NULL THEN
        RAISE EXCEPTION 'the item type "tag" exists with kind "%": rename it before upgrading, tag items need the name', found;
    END IF;
    SELECT t.machine_name INTO found FROM site_item_type s JOIN tenant t ON t.id = s.tenant_id
    WHERE s.type = 'tag' LIMIT 1;
    IF found IS NOT NULL THEN
        RAISE EXCEPTION 'the site "%" has an item type "tag" of its own: rename it before upgrading, tag items need the name', found;
    END IF;
END;
$$;

ALTER TABLE item ADD COLUMN category_id VARCHAR(32);

ALTER TABLE item
    ADD CONSTRAINT item_category_of_kind CHECK (category_id IS NULL OR kind = 2) NOT VALID;

ALTER TABLE category ADD COLUMN tag_type TEXT NOT NULL DEFAULT 'tag';

CREATE TABLE item_tag_parent (
    tag_id    UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    parent_id UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    tenant_id UUID NOT NULL,
    PRIMARY KEY (tag_id, parent_id),
    CHECK (tag_id <> parent_id)
);

-- The children of a tag, and every level of a descendant walk.
CREATE INDEX idx_item_tag_parent_parent ON item_tag_parent (parent_id);

-- Making a type gives the `system` role `create <type> content`. No such grant
-- makes a comment or a tag, so a type of either kind gives none.
CREATE OR REPLACE FUNCTION item_type_grant_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind NOT IN ('comment', 'tag') THEN
        PERFORM grant_system_create(NEW.type);
    END IF;
    RETURN NULL;
END;
$$;

-- The default tag type: the title is the label; a description, a weight, a
-- slug unique in the category (`idx_item_tag_slug`) and the parents, which the
-- kernel writes. `has_page` is off: a tag is shown on its category's pages.
INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind)
VALUES ('tag', 'Tag', 'A tag of a category.', TRUE, 'Label', 'core',
       '{
          "has_page": false,
          "title_constraints": {"max_length": 255},
          "fields": [
            {"field_name": "description", "field_type": "TextLong", "label": "Description",
             "required": false, "cardinality": 1, "settings": {}},
            {"field_name": "weight", "field_type": "Integer", "label": "Weight",
             "required": false, "cardinality": 1,
             "settings": {"constraints": {"min": -32768, "max": 32767}}},
            {"field_name": "slug", "field_type": {"Text": {"max_length": 128}}, "label": "Slug",
             "required": false, "cardinality": 1, "settings": {}},
            {"field_name": "parent", "field_type": {"RecordReference": "tag"},
             "label": "Parents", "required": false, "cardinality": -1,
             "settings": {"system": true}}
          ]
        }'::jsonb,
       'tag')
ON CONFLICT (type) DO NOTHING;
