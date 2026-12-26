-- Comments as items (BG11 part 8): where a comment is, and the type.
--
-- A comment is an item of kind `comment` (code 1, registered by
-- 20261231003300_item_kinds.sql). Two columns say where it is, both NULL for
-- every other kind:
--
--   `host_id`: the item the comment is on. Deleting the host deletes its
--     comments (`ON DELETE CASCADE`), found by the index of the next file.
--   `thread`: the comment's key in the host's thread, one segment per level
--     joined by `.`, each a length digit and a base 36 number (`1a` < `1a.10`
--     < `1a.11` < `1b`). A comment's key starts every key below it, so its
--     replies are one range. Compared byte by byte, so `COLLATE "C"`.
--
-- Nothing writes such an item but `ItemService` (`content::comment_kind`),
-- and no route calls it yet: comments are still rows of `comment`.
--
-- A status of 2 (pending) or 3 (spam) is a comment's alone. The check is added
-- `NOT VALID`, which takes no scan under the lock; the last file of this
-- change settles the rows there are and validates it.
--
-- Compatible: two nullable columns with no default, a type nothing lists, and
-- a check on values the previous release gives no meaning.
-- trovato:contract 0.107.0: `item_status_of_kind` refuses statuses 2 and 3 on anything but a comment; the previous release offers and writes 0 and 1 alone, and names the constraint in no `ON CONFLICT`

ALTER TABLE item
    ADD COLUMN host_id UUID REFERENCES item(id) ON DELETE CASCADE,
    ADD COLUMN thread TEXT COLLATE "C";

ALTER TABLE item
    ADD CONSTRAINT item_status_of_kind CHECK (
        CASE WHEN kind = 1 THEN status BETWEEN 0 AND 3 ELSE status NOT IN (2, 3) END
    ) NOT VALID;

-- Making a type gives the `system` role `create <type> content`. No such grant
-- makes a comment (`post comments` does), so a comment type gives none.
CREATE OR REPLACE FUNCTION item_type_grant_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind <> 'comment' THEN
        PERFORM grant_system_create(NEW.type);
    END IF;
    RETURN NULL;
END;
$$;

-- The default comment type. A network or a site that already uses the name
-- `comment` for a type of its own keeps it, and has no comment items until
-- that type is renamed. `has_page` is off: a comment is shown on its host.
INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind)
SELECT 'comment', 'Comment', 'A comment on an item.', TRUE, 'Subject', 'core',
       '{
          "has_page": false,
          "title_constraints": {"max_length": 255},
          "rules": [{"at_least_one": ["title", "body"]}],
          "fields": [
            {"field_name": "body", "field_type": "TextLong", "label": "Comment",
             "required": false, "cardinality": 1, "settings": {}},
            {"field_name": "parent", "field_type": {"RecordReference": "comment"},
             "label": "In reply to", "required": false, "cardinality": 1,
             "settings": {"system": true}},
            {"field_name": "tombstone", "field_type": "Boolean", "label": "Erased",
             "required": false, "cardinality": 1, "settings": {"system": true}}
          ]
        }'::jsonb,
       'comment'
WHERE NOT EXISTS (SELECT 1 FROM site_item_type WHERE type = 'comment')
ON CONFLICT (type) DO NOTHING;
