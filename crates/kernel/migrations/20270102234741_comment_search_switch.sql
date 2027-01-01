-- Each comment has its own search entry, 6 of 9: a host's vector stops holding the
-- words of its thread, and a comment's write stops touching its host.
--
-- Every comment has its entry and the entries have their index, so this release finds
-- a host by its comments from here on. The release before reads the host's vector, in
-- which the words of its thread stay until file 7 reaches it: no comment is lost to
-- both at once.

-- A comment posted while the hosts are listed below would put its words into a host
-- that is not on the list. So whoever writes now is waited for.
LOCK TABLE item IN SHARE ROW EXCLUSIVE MODE;

-- The hosts whose vectors still hold words of their threads, one that is deleted
-- meanwhile among them. File 9 drops it: with a foreign key to `item` that would hold off
-- every read of `item` until the reads before it are done.
CREATE TABLE comment_search_host_left (
    host_id UUID PRIMARY KEY
);
INSERT INTO comment_search_host_left (host_id)
SELECT DISTINCT host_id FROM item WHERE kind = 1 AND host_id IS NOT NULL;

-- A write of comments queues each host for the static search index, which holds a
-- host's page with its comments. The host's row stays as it is, but for the one time
-- its vector still holds its thread: a comment that is hidden now would be found by it.
CREATE OR REPLACE FUNCTION comment_hosts_written(p_hosts UUID[]) RETURNS VOID LANGUAGE plpgsql AS $$
DECLARE
    host UUID;
BEGIN
    IF p_hosts IS NULL OR current_setting('trovato.comment_move', true) = 'on' THEN
        RETURN;
    END IF;
    -- A host deleted with its comments is no longer here.
    FOR host IN SELECT id FROM item WHERE id = ANY(p_hosts) ORDER BY id LOOP
        IF EXISTS (SELECT 1 FROM comment_search_host_left WHERE host_id = host) THEN
            UPDATE item SET search_vector = item_search_vector(id, type, title, fields, tenant_id)
            WHERE id = host;
            DELETE FROM comment_search_host_left WHERE host_id = host;
        END IF;
        PERFORM search_index_queue_put(host, NULL, 1::smallint, 'comment');
    END LOOP;
END;
$$;

CREATE OR REPLACE FUNCTION item_search_update() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- A comment's is written by `trg_item_search_comment`.
    IF NEW.kind = 1 THEN
        RETURN NEW;
    END IF;
    NEW.search_vector := item_search_vector(NEW.id, NEW.type, NEW.title, NEW.fields, NEW.tenant_id);
    RETURN NEW;
END;
$$;

-- As 20270102190531_search_weights_and_lenses_per_site.sql has it, which this
-- replaces, without the words of the comments. The switches that leave comments out
-- of search are read by the search itself (`crates/kernel/src/search/entries.rs`).
CREATE OR REPLACE FUNCTION item_search_vector(p_id UUID, p_type TEXT, p_title TEXT, p_fields JSONB,
                                   p_tenant UUID DEFAULT NULL)
RETURNS tsvector
LANGUAGE plpgsql STABLE SET enable_seqscan TO 'off' AS $$
DECLARE
    site UUID := p_tenant;
    field RECORD;
    vector tsvector;
    field_value TEXT;
    switches JSONB;
    type_settings JSONB;
    kind_searchable BOOLEAN;
    kind_name TEXT;
    source_name TEXT;
BEGIN
    IF site IS NULL THEN
        SELECT tenant_id INTO site FROM item WHERE id = p_id;
    END IF;
    SELECT it.settings, k.searchable, k.name INTO type_settings, kind_searchable, kind_name
    FROM item_type_of(site, p_type) it
    LEFT JOIN item_kind k ON k.name = it.kind;
    -- A comment has an entry of its own (`comment_entry_write`), never one from here.
    IF kind_name = 'comment' THEN
        RETURN ''::tsvector;
    END IF;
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
            WHERE f.tenant_id = site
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

    vector := setweight(to_tsvector('english', COALESCE(p_title, '')), 'A');

    FOR field IN
        WITH field_kinds AS (
            -- Every field's real kind, read once so a name reaching `names`
            -- through its search weights (an admin can give any field name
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
            FROM jsonb_array_elements(
                     CASE WHEN jsonb_typeof(type_settings->'fields') = 'array'
                          THEN type_settings->'fields' ELSE '[]'::jsonb END
                 ) AS def
        ),
        declared AS (
            SELECT field_name, kind, allowed_values FROM field_kinds
            WHERE kind IN ('text', 'link', 'list')
        ),
        weights AS (
            SELECT w.field_name, w.weight FROM search_weights_of(site, p_type) w
        ),
        names AS (
            SELECT field_name, kind, allowed_values FROM declared
            UNION
            SELECT c.field_name, COALESCE(fk.kind, 'text') AS kind, fk.allowed_values
            FROM weights c
            LEFT JOIN field_kinds fk ON fk.field_name = c.field_name
            WHERE COALESCE(fk.kind, 'text') <> 'telephone'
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
        LEFT JOIN weights c ON c.field_name = n.field_name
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

    RETURN vector;
END;
$$;

-- Write the vector of every host left, `batch` at a time, each batch committed on its
-- own. A run that was stopped is run again, and goes on with those still listed.
CREATE PROCEDURE comment_search_hosts(batch INT)
LANGUAGE plpgsql AS $$
DECLARE
    hosts UUID[];
BEGIN
    LOOP
        SELECT array_agg(host_id) INTO hosts FROM (
            SELECT host_id FROM comment_search_host_left ORDER BY host_id LIMIT batch) b;
        EXIT WHEN hosts IS NULL;
        -- Locked in the order of their ids, as every write of several hosts does.
        PERFORM 1 FROM item WHERE id = ANY(hosts) ORDER BY id FOR NO KEY UPDATE;
        UPDATE item SET search_vector = item_search_vector(id, type, title, fields, tenant_id)
        WHERE id = ANY(hosts);
        DELETE FROM comment_search_host_left WHERE host_id = ANY(hosts);
        COMMIT;
    END LOOP;
END;
$$;
