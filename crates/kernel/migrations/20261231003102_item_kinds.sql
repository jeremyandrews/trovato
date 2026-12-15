-- Item kinds (BG11 part 5a).
--
-- Content, comments, category tags, form submissions and user profiles are all
-- items in one `item` table, told apart by a kind. The kind is set on the type
-- when the type is created; each item row carries a copy as a small code, so a
-- listing filters on `kind = 0` without joining `item_type`, and a later part
-- can key partial indexes on it.
--
-- The kinds are rows, not code: registering a kind is one `INSERT` into
-- `item_kind`, and nothing in SQL or Rust lists their names. `item_type.kind`
-- names a row; `item.kind` copies its code. `searchable` says whether items of
-- the kind enter the search index. The table is global (no `tenant_id`): the
-- kinds are the same for every site. The five seeded here:
--
--   name      code   searchable
--   content   0      yes (the default kind)
--   comment   1      yes
--   tag       2      no
--   form      3      no
--   profile   4      no
--
-- Every existing type is content and every existing item is content: both
-- columns take a constant default, which does not rewrite the table. The
-- previous release never reads either column, and its inserts take the
-- defaults. This file creates no index beyond the new table's own keys.

CREATE TABLE item_kind (
    code SMALLINT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    searchable BOOLEAN NOT NULL
);

INSERT INTO item_kind (code, name, searchable) VALUES
    (0, 'content', TRUE),
    (1, 'comment', TRUE),
    (2, 'tag', FALSE),
    (3, 'form', FALSE),
    (4, 'profile', FALSE);

ALTER TABLE item_type
    ADD COLUMN kind TEXT NOT NULL DEFAULT 'content' REFERENCES item_kind (name);

ALTER TABLE item
    ADD COLUMN kind SMALLINT NOT NULL DEFAULT 0;

-- The code of a kind name. A name no kind has is content (0), so an item of a
-- type that is not in `item_type` (a site's own type) is content.
CREATE OR REPLACE FUNCTION item_kind_code(p_kind TEXT) RETURNS SMALLINT AS $$
    SELECT COALESCE((SELECT code FROM item_kind WHERE name = p_kind), 0::smallint)
$$ LANGUAGE sql STABLE;

-- Set `item.kind` from the item's type, whatever the writer sent, so the
-- writers that bypass `ItemService` (an import, a config import, generated
-- items, a stage publish) cannot store a submission as content. Changing an
-- item's type to a type of another kind is refused.
CREATE OR REPLACE FUNCTION item_set_kind() RETURNS trigger AS $$
DECLARE
    type_kind SMALLINT;
BEGIN
    -- FOR SHARE, not the FOR KEY SHARE of the type check: a change of the
    -- type's kind (an update of a non-key column) waits for this insert to
    -- commit, where its `EXISTS` then sees the item, and an insert that finds
    -- the kind mid-change waits for it and reads the committed one.
    SELECT item_kind_code(kind) INTO type_kind FROM item_type WHERE type = NEW.type FOR SHARE;
    NEW.kind := COALESCE(type_kind, 0);
    IF TG_OP = 'UPDATE' AND NEW.kind IS DISTINCT FROM OLD.kind THEN
        RAISE EXCEPTION 'cannot change the type of item % from % to %: their kinds differ (% and %)',
            OLD.id, OLD.type, NEW.type, OLD.kind, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_set_kind';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- OF type, kind: an update of the kind alone is corrected to the type's kind
-- too, so no writer can show a submission as content.
CREATE TRIGGER item_set_kind
    BEFORE INSERT OR UPDATE OF type, kind ON item
    FOR EACH ROW EXECUTE FUNCTION item_set_kind();

-- A type's kind cannot change once it has items. `idx_item_type` serves the
-- `EXISTS`.
CREATE OR REPLACE FUNCTION item_type_keep_kind() RETURNS trigger AS $$
BEGIN
    IF NEW.kind IS DISTINCT FROM OLD.kind
       AND EXISTS (SELECT 1 FROM item WHERE type = OLD.type) THEN
        RAISE EXCEPTION 'cannot change the kind of item type % from % to %: it has items',
            OLD.type, OLD.kind, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_type_keep_kind';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER item_type_keep_kind
    BEFORE UPDATE OF kind ON item_type
    FOR EACH ROW EXECUTE FUNCTION item_type_keep_kind();

-- Redefine item_search_vector: a type whose kind is not searchable gets an
-- empty vector. Unchanged otherwise from its last definition
-- (20261231001901_item_search_vector_has_page.sql).
CREATE OR REPLACE FUNCTION item_search_vector(
    p_id UUID,
    p_type TEXT,
    p_title TEXT,
    p_fields JSONB
) RETURNS tsvector AS $$
DECLARE
    field RECORD;
    vector tsvector;
    field_value TEXT;
    comment_text TEXT;
    switches JSONB;
    item_comment_mode TEXT;
    type_settings JSONB;
    kind_searchable BOOLEAN;
BEGIN
    SELECT it.settings, k.searchable INTO type_settings, kind_searchable
    FROM item_type it
    LEFT JOIN item_kind k ON k.name = it.kind
    WHERE it.type = p_type;
    -- Only the kinds marked searchable are searched (item kinds, BG11 part 5a).
    IF kind_searchable IS NOT NULL AND NOT kind_searchable THEN
        RETURN ''::tsvector;
    END IF;
    IF type_settings->>'has_page' = 'false' THEN
        RETURN ''::tsvector;
    END IF;

    switches := type_settings->'search';
    IF jsonb_typeof(switches) = 'object' AND switches->'include' = 'false'::jsonb THEN
        RETURN ''::tsvector;
    END IF;

    SELECT comment_mode INTO item_comment_mode FROM item WHERE id = p_id;

    vector := setweight(to_tsvector('english', COALESCE(p_title, '')), 'A');

    FOR field IN
        WITH field_kinds AS (
            -- Every field's real kind, read once so a name reaching `names`
            -- through `search_field_config` (an admin can give any field name
            -- a search weight there, not only a text one) is judged by what
            -- it actually is, not assumed to be text: a Telephone field given
            -- a weight that way must still never be indexed.
            SELECT def->>'field_name' AS field_name,
                   CASE
                       WHEN def->'field_type' = '"Link"'::jsonb THEN 'link'
                       WHEN def->'field_type' = '"List"'::jsonb THEN 'list'
                       WHEN def->'field_type' = '"Telephone"'::jsonb THEN 'telephone'
                       WHEN def->'field_type' = '"TextLong"'::jsonb THEN 'text'
                       WHEN jsonb_typeof(def->'field_type') = 'object'
                            AND def->'field_type' ? 'Text' THEN 'text'
                       ELSE NULL
                   END AS kind,
                   def->'settings'->'allowed_values' AS allowed_values
            FROM item_type it,
                 jsonb_array_elements(
                     CASE WHEN jsonb_typeof(it.settings->'fields') = 'array'
                          THEN it.settings->'fields' ELSE '[]'::jsonb END
                 ) AS def
            WHERE it.type = p_type
        ),
        declared AS (
            SELECT field_name, kind, allowed_values FROM field_kinds
            WHERE kind IN ('text', 'link', 'list')
        ),
        names AS (
            SELECT field_name, kind, allowed_values FROM declared
            UNION
            SELECT c.field_name, COALESCE(fk.kind, 'text') AS kind, fk.allowed_values
            FROM search_field_config c
            LEFT JOIN field_kinds fk ON fk.field_name = c.field_name
            WHERE c.bundle = p_type
              AND COALESCE(fk.kind, 'text') <> 'telephone'
            UNION
            -- The long text field's fallback names (BL-21) assumed a field by
            -- either name is text, which held until a type could name a field
            -- `field_body` or `body` and give it a different kind: looked up
            -- the same way, so a Telephone field with one of those names is
            -- excluded here too, not indexed by name alone.
            SELECT bf.name, COALESCE(fk.kind, 'text') AS kind, fk.allowed_values
            FROM unnest(ARRAY['field_body', 'body']) AS bf(name)
            LEFT JOIN field_kinds fk ON fk.field_name = bf.name
            WHERE COALESCE(fk.kind, 'text') <> 'telephone'
        )
        SELECT n.field_name, COALESCE(c.weight, 'D') AS weight, n.kind, n.allowed_values
        FROM names n
        LEFT JOIN search_field_config c
            ON c.bundle = p_type AND c.field_name = n.field_name
        WHERE n.field_name IS NOT NULL
    LOOP
        IF field.kind = 'link' THEN
            IF jsonb_typeof(p_fields->field.field_name) = 'array' THEN
                SELECT string_agg(elem->>'title', ' ') INTO field_value
                FROM jsonb_array_elements(p_fields->field.field_name) AS elem;
            ELSE
                field_value := p_fields->field.field_name->>'title';
            END IF;
        ELSIF field.kind = 'list' THEN
            IF jsonb_typeof(p_fields->field.field_name) = 'array' THEN
                SELECT string_agg(av->>'label', ' ') INTO field_value
                FROM jsonb_array_elements(p_fields->field.field_name) AS k
                JOIN jsonb_array_elements(COALESCE(field.allowed_values, '[]'::jsonb)) AS av
                    ON av->>'key' = (k #>> '{}');
            ELSE
                SELECT av->>'label' INTO field_value
                FROM jsonb_array_elements(COALESCE(field.allowed_values, '[]'::jsonb)) AS av
                WHERE av->>'key' = (p_fields->field.field_name #>> '{}');
            END IF;
        ELSE
            field_value := COALESCE(
                p_fields->field.field_name->>'value',
                CASE WHEN jsonb_typeof(p_fields->field.field_name) = 'string'
                     THEN p_fields->>field.field_name END
            );
            IF p_fields->field.field_name->>'summary' IS NOT NULL THEN
                field_value := COALESCE(field_value, '') || ' '
                    || (p_fields->field.field_name->>'summary');
            END IF;
        END IF;

        IF field_value IS NOT NULL AND field_value <> '' THEN
            vector := vector || setweight(
                to_tsvector('english', regexp_replace(field_value, '<[^>]*>', ' ', 'g')),
                field.weight::"char"
            );
        END IF;
    END LOOP;

    IF jsonb_typeof(switches) = 'object' AND switches->'comments' = 'false'::jsonb THEN
        RETURN vector;
    END IF;

    -- An item whose own comment setting is hidden is searched without its
    -- comments (B239, 20261214000001_item_comment_mode.sql), kept here since
    -- this migration replaces the function after it.
    IF item_comment_mode = 'hidden' THEN
        RETURN vector;
    END IF;

    WITH RECURSIVE visible AS (
        SELECT id, COALESCE(subject || ' ', '') || body AS body FROM comment
        WHERE item_id = p_id AND parent_id IS NULL AND status = 1
        UNION ALL
        SELECT c.id, COALESCE(c.subject || ' ', '') || c.body FROM comment c
        JOIN visible v ON c.parent_id = v.id
        WHERE c.status = 1
    )
    SELECT string_agg(body, ' ') INTO comment_text FROM visible;

    IF comment_text IS NOT NULL AND comment_text <> '' THEN
        vector := vector || setweight(
            to_tsvector('english', regexp_replace(comment_text, '<[^>]*>', ' ', 'g')),
            'D'
        );
    END IF;

    RETURN vector;
END;
$$ LANGUAGE plpgsql STABLE;

-- No backfill here: saving the setting recomputes the type's vectors.
