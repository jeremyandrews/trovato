-- The words of a media item, 1 of 2: the rule and the procedure (BG15 part 7).
--
-- A media item gets a search vector of its own: its name (weight A), its
-- alternative text (B), its caption (C) and the name of its file (D), which is
-- read with its punctuation taken for spaces too, so `summer-beach_01.jpg` is
-- found by "beach". The media library's words filter reads it. Public search
-- shows content alone and never returns media: the kind stays unsearchable
-- (`item_kind.searchable`), and every search statement asks for content.
--
-- A field limited to some roles is left out, as it is for content, the source
-- field included. The file is the one the source field names in the item's own
-- site: the id is matched with the site, so a value naming another site's file
-- adds no words. The function so takes the item's site: the row trigger passes
-- the row's own, which exists before the row does; the four argument form every
-- other caller uses reads it from the row.
--
-- The rest of the function is 20270101022115_search_vector_skips_item_links.sql,
-- which this replaces.
--
-- Compatible: the previous release never shows a media item for its vector.
CREATE OR REPLACE FUNCTION item_search_vector(
    p_id UUID,
    p_type TEXT,
    p_title TEXT,
    p_fields JSONB,
    p_tenant UUID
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
    kind_name TEXT;
    source_name TEXT;
BEGIN
    SELECT it.settings, k.searchable, k.name INTO type_settings, kind_searchable, kind_name
    FROM item_type it
    LEFT JOIN item_kind k ON k.name = it.kind
    WHERE it.type = p_type;
    -- A media item: its name, alternative text, caption and file name, under
    -- the names the default types and the old type `media` give them.
    IF kind_name = 'media' THEN
        vector := setweight(to_tsvector('english', COALESCE(p_title, '')), 'A');
        FOR field IN
            SELECT words.field_name, words.weight
            FROM (VALUES ('alt', 'B'), ('field_alt_text', 'B'),
                         ('caption', 'C'), ('field_caption', 'C')) AS words(field_name, weight)
            WHERE NOT EXISTS (
                SELECT 1 FROM jsonb_array_elements(
                    CASE WHEN jsonb_typeof(type_settings->'fields') = 'array'
                         THEN type_settings->'fields' ELSE '[]'::jsonb END) AS def
                WHERE def->>'field_name' = words.field_name
                  -- Limited as the kernel reads it; see `limited` below.
                  AND jsonb_typeof(def->'settings'->'access') = 'object'
                  AND ((def->'settings'->'access') - 'view'::text - 'edit'::text) = '{}'::jsonb
                  AND def->'settings'->'access'->'view' = 'true'::jsonb
                  AND COALESCE(jsonb_typeof(def->'settings'->'access'->'edit') = 'boolean', true))
        LOOP
            field_value := COALESCE(
                p_fields->field.field_name->>'value',
                CASE WHEN jsonb_typeof(p_fields->field.field_name) = 'string'
                     THEN p_fields->>field.field_name END
            );
            IF field_value IS NOT NULL AND field_value <> '' THEN
                vector := vector || setweight(
                    to_tsvector('english', regexp_replace(field_value, '<[^>]*>', ' ', 'g')),
                    field.weight::"char"
                );
            END IF;
        END LOOP;
        -- The source field holds a file's id: a string, or a list of them, each
        -- trimmed, the first that is an id taken, as the kernel reads a File
        -- field (content::file_refs). A value of any other shape (a remote
        -- video's address) names no file. The file is one of the item's site.
        source_name := type_settings->'media'->>'source_field';
        field_value := NULL;
        IF source_name IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM jsonb_array_elements(
                CASE WHEN jsonb_typeof(type_settings->'fields') = 'array'
                     THEN type_settings->'fields' ELSE '[]'::jsonb END) AS def
            WHERE def->>'field_name' = source_name
              AND jsonb_typeof(def->'settings'->'access') = 'object'
              AND ((def->'settings'->'access') - 'view'::text - 'edit'::text) = '{}'::jsonb
              AND def->'settings'->'access'->'view' = 'true'::jsonb
              AND COALESCE(jsonb_typeof(def->'settings'->'access'->'edit') = 'boolean', true))
        THEN
            SELECT f.filename INTO field_value
            FROM file_managed f
            WHERE f.tenant_id = p_tenant
              AND f.id = (
                  SELECT s.v::uuid
                  FROM (SELECT btrim(e.v #>> '{}', E' \t\r\n') AS v, e.n
                        FROM jsonb_array_elements(
                            CASE jsonb_typeof(p_fields->source_name)
                                WHEN 'array' THEN p_fields->source_name
                                WHEN 'string' THEN jsonb_build_array(p_fields->source_name)
                                ELSE '[]'::jsonb END) WITH ORDINALITY AS e(v, n)
                        WHERE jsonb_typeof(e.v) = 'string') s
                  WHERE s.v ~* '^[0-9a-f]{8}-?([0-9a-f]{4}-?){3}[0-9a-f]{12}$'
                  ORDER BY s.n
                  LIMIT 1);
        END IF;
        IF field_value IS NOT NULL THEN
            vector := vector || setweight(
                to_tsvector('english', field_value || ' '
                    || regexp_replace(field_value, '[^[:alnum:]]+', ' ', 'g')),
                'D'
            );
        END IF;
        RETURN vector;
    END IF;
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

-- The vector of an item that is already written, in its own site: what every
-- caller but the row trigger asks for.
CREATE OR REPLACE FUNCTION item_search_vector(
    p_id UUID,
    p_type TEXT,
    p_title TEXT,
    p_fields JSONB
) RETURNS tsvector AS $$
    SELECT item_search_vector(p_id, p_type, p_title, p_fields,
                              (SELECT i.tenant_id FROM item i WHERE i.id = p_id));
$$ LANGUAGE sql STABLE;

-- The row trigger passes the row's own site, which an inserted row has before
-- it can be read.
CREATE OR REPLACE FUNCTION item_search_update() RETURNS trigger AS $$
BEGIN
    NEW.search_vector := item_search_vector(NEW.id, NEW.type, NEW.title, NEW.fields, NEW.tenant_id);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Write the vector of every media item of every site, `batch` rows at a time,
-- each batch committed on its own. A run that was stopped is run again: it
-- writes only the vectors that are not what they should be. Only
-- `search_vector` changes, so no version is made and nothing is queued.
CREATE OR REPLACE PROCEDURE media_library_words(batch INT)
LANGUAGE plpgsql AS $$
DECLARE
    after UUID := '00000000-0000-0000-0000-000000000000';
    last UUID;
BEGIN
    LOOP
        SELECT b.id INTO last FROM (
            SELECT i.id FROM item i WHERE i.id > after ORDER BY i.id LIMIT batch
        ) b ORDER BY b.id DESC LIMIT 1;
        EXIT WHEN last IS NULL;
        UPDATE item i SET search_vector = w.vector
        FROM (
            SELECT m.id, item_search_vector(m.id, m.type, m.title, m.fields, m.tenant_id) AS vector
            FROM item m
            WHERE m.id > after AND m.id <= last AND m.kind = 5
            ORDER BY m.id FOR NO KEY UPDATE OF m
        ) w
        WHERE i.id = w.id AND i.search_vector IS DISTINCT FROM w.vector;
        COMMIT;
        after := last;
    END LOOP;
END;
$$;
