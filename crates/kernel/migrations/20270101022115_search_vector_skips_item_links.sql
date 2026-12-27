-- The text of a link to an item is not in the search vector (BG15 part 18).
--
-- The vector is one per item for every viewer, and a link that names an item
-- (`target_item`) is shown, its own text with it, only to who may see that
-- item: its words would find the page for somebody it hides them from. The
-- text of a link to an address is searched as before. No vector is computed
-- again, since no link names an item before this release. The rest of the
-- function is 20261231185516_incompatible_comments_into_items.sql, which this
-- replaces.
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
                   def->'settings'->'allowed_values' AS allowed_values,
                   -- The limit the kernel reads (field_limits.rs): an object of
                   -- only boolean view and edit, with view true. Anything else
                   -- is open there, so it is not left out here.
                   (jsonb_typeof(def->'settings'->'access') = 'object'
                    AND ((def->'settings'->'access') - 'view'::text - 'edit'::text) = '{}'::jsonb
                    AND def->'settings'->'access'->'view' = 'true'::jsonb
                    AND COALESCE(jsonb_typeof(def->'settings'->'access'->'edit') = 'boolean', true)
                   ) AS limited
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
        SELECT n.field_name, COALESCE(c.weight, 'D') AS weight, n.kind, n.allowed_values,
               EXISTS (SELECT 1 FROM field_kinds k
                       WHERE k.field_name = n.field_name AND k.limited) AS limited
        FROM names n
        LEFT JOIN search_field_config c
            ON c.bundle = p_type AND c.field_name = n.field_name
        WHERE n.field_name IS NOT NULL
    LOOP
        IF field.limited THEN
            CONTINUE;
        END IF;
        IF field.kind = 'link' THEN
            IF jsonb_typeof(p_fields->field.field_name) = 'array' THEN
                SELECT string_agg(elem->>'title', ' ') INTO field_value
                FROM jsonb_array_elements(p_fields->field.field_name) AS elem
                WHERE elem->'target_item' IS NULL;
            ELSIF p_fields->field.field_name->'target_item' IS NULL THEN
                field_value := p_fields->field.field_name->>'title';
            ELSE
                field_value := NULL;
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

    comment_text := comment_words(p_id);

    IF comment_text IS NOT NULL AND comment_text <> '' THEN
        vector := vector || setweight(
            to_tsvector('english', regexp_replace(comment_text, '<[^>]*>', ' ', 'g')),
            'D'
        );
    END IF;

    RETURN vector;
END;
$$ LANGUAGE plpgsql STABLE SET enable_seqscan = off;
