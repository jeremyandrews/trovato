-- Every site has its own search weights and lenses (hosted tenancy part S11,
-- docs/design/hosted-tenancy.md, "What S11 built").
--
-- `search_field_config` and `lens_config` hold what the kernel and the plugins
-- ship, under the keys the plugins' migrations write. `site_search_field_config`
-- and `site_lens_config` hold what a site set, the main site included. A site
-- reads its own, else what is shipped: for the weights of a type as one set, in
-- `search_weights_of`, and for one lens in `crates/kernel/src/display/store.rs`.
--
-- What this file does:
--
--   1. The two tables, and the triggers that keep their rows to the types their
--      site has.
--   2. Copies each weight and lens an operator had set to every site that has
--      the type, so that no site's search or pages change, and marks the shared
--      row: it was never shipped.
--   3. `search_weights_of`, and `item_search_vector` reading the weights
--      through it.
--
-- It only adds, so it needs no planned downtime: an old server reads the marked
-- rows as before, and does not know the mark. A weight it writes reaches no
-- search where the sites have copies.

-- An old server's write of a weight or lens waits for the copies.
LOCK TABLE search_field_config, lens_config IN SHARE ROW EXCLUSIVE MODE;

-- ---------------------------------------------------------------------------
-- 1. The tables
-- ---------------------------------------------------------------------------

-- A site's own set of one type also has a row that names no field and has no
-- weight: with it a set may be empty, and is one row to lock for a change.
CREATE TABLE site_search_field_config (
    tenant_id UUID NOT NULL REFERENCES tenant (id) ON DELETE CASCADE,
    item_type VARCHAR(32) NOT NULL,
    field_name VARCHAR(64) NOT NULL,
    -- The id its config file is named by.
    id UUID NOT NULL DEFAULT gen_random_uuid(),
    weight CHAR(1) CHECK (weight IN ('A', 'B', 'C', 'D')),
    PRIMARY KEY (tenant_id, item_type, field_name),
    UNIQUE (tenant_id, id),
    CHECK ((field_name = '') = (weight IS NULL))
);

CREATE TABLE site_lens_config (
    tenant_id UUID NOT NULL REFERENCES tenant (id) ON DELETE CASCADE,
    item_type VARCHAR(64) NOT NULL,
    lens VARCHAR(64) NOT NULL CHECK (lens ~ '^[a-z][a-z0-9_]*$'),
    config JSONB NOT NULL,
    -- Unix seconds: its version.
    changed BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, item_type, lens)
);

-- A site sets the weights and lenses of the types it has. FOR KEY SHARE, as a
-- foreign key would take it: a concurrent delete of the type waits for this
-- transaction, and its trigger below then takes the row.
CREATE FUNCTION site_type_settings_have_a_type() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM site_item_type
        WHERE tenant_id = NEW.tenant_id AND type = NEW.item_type FOR KEY SHARE;
    IF NOT FOUND THEN
        PERFORM 1 FROM item_type
            WHERE type = NEW.item_type
              AND (NOT template OR NEW.tenant_id = '0193a5a0-0001-7000-8000-000000000001')
            FOR KEY SHARE;
    END IF;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'item type % is not a type of this site', NEW.item_type
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER site_type_settings_have_a_type
    BEFORE INSERT OR UPDATE OF tenant_id, item_type ON site_search_field_config
    FOR EACH ROW EXECUTE FUNCTION site_type_settings_have_a_type();
CREATE TRIGGER site_type_settings_have_a_type
    BEFORE INSERT OR UPDATE OF tenant_id, item_type ON site_lens_config
    FOR EACH ROW EXECUTE FUNCTION site_type_settings_have_a_type();

-- They go when the site has no type of the name left: a changed type put back as
-- shipped keeps them. A deletion of the site takes them by the foreign key.
CREATE FUNCTION site_type_settings_go_with_the_type() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    site UUID := CASE WHEN TG_TABLE_NAME = 'site_item_type'
                      THEN (to_jsonb(OLD) ->> 'tenant_id')::uuid END;
BEGIN
    DELETE FROM site_search_field_config w
    WHERE w.item_type = OLD.type AND (site IS NULL OR w.tenant_id = site)
      AND NOT EXISTS (SELECT 1 FROM item_type_of(w.tenant_id, w.item_type));
    DELETE FROM site_lens_config l
    WHERE l.item_type = OLD.type AND (site IS NULL OR l.tenant_id = site)
      AND NOT EXISTS (SELECT 1 FROM item_type_of(l.tenant_id, l.item_type));
    RETURN NULL;
END;
$$;
CREATE TRIGGER site_type_settings_go_with_the_type
    AFTER DELETE OR UPDATE OF type, template ON item_type
    FOR EACH ROW EXECUTE FUNCTION site_type_settings_go_with_the_type();
CREATE TRIGGER site_type_settings_go_with_the_type
    AFTER DELETE OR UPDATE OF type ON site_item_type
    FOR EACH ROW EXECUTE FUNCTION site_type_settings_go_with_the_type();

-- ---------------------------------------------------------------------------
-- 2. What an operator had set is each site's own
-- ---------------------------------------------------------------------------

-- True for a row an operator had set, which every site that read it has its own
-- copy of: only an old server still reads it. A later release drops these
-- rows and the columns.
ALTER TABLE search_field_config ADD COLUMN superseded BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE lens_config ADD COLUMN superseded BOOLEAN NOT NULL DEFAULT FALSE;
-- What the plugin ships in place of such a lens, where that is known.
ALTER TABLE lens_config ADD COLUMN shipped JSONB;

DO $$
DECLARE
    -- A plugin outside this repository may have shipped a weight or a lens, and
    -- nothing says which. The two lenses the repository's plugins ship are below;
    -- no plugin of it ships a weight.
    outside BOOLEAN := EXISTS (SELECT 1 FROM plugin_migration
                               WHERE plugin NOT LIKE 'trovato\_%' AND plugin NOT LIKE 'test\_%'
                                 AND plugin NOT IN ('goose', 'ritrovo_importer'));
    -- As a lens an operator's `config import` wrote has them.
    defaults JSONB := '{"layout": "stack", "groups": []}';
BEGIN
    CREATE TEMPORARY TABLE set_lens ON COMMIT DROP AS
    SELECT l.item_type, l.lens,
           -- What the plugin ships comes back once an operator's is given up, if
           -- this install has the plugin.
           CASE WHEN EXISTS (SELECT 1 FROM plugin_migration m WHERE m.plugin = s.plugin)
                THEN s.config END AS shipped,
           -- Of a type such a plugin brings, or written within a minute of a
           -- migration of one, or at a time no server's clock gives: perhaps
           -- shipped. For such a type the time tells nothing: a migration may write
           -- any, and a plugin installed again has a later one than its rows.
           (s.config IS NULL
            AND (EXISTS (SELECT 1 FROM item_type t
                         WHERE t.type = l.item_type
                           AND t.plugin NOT LIKE 'trovato\_%' AND t.plugin NOT LIKE 'test\_%'
                           AND t.plugin NOT IN ('goose', 'ritrovo_importer')
                           AND (EXISTS (SELECT 1 FROM plugin_status p WHERE p.name = t.plugin)
                                OR EXISTS (SELECT 1 FROM plugin_migration m
                                           WHERE m.plugin = t.plugin)))
                 OR (outside
                     AND (l.changed < 1000000000
                          OR EXISTS (SELECT 1 FROM plugin_migration m
                                     WHERE abs(m.applied_at - l.changed) <= 60
                                       AND m.plugin NOT LIKE 'trovato\_%'))))) AS unsure
    FROM lens_config l
    LEFT JOIN (VALUES
        ('media', 'full', 'trovato_media',
         '{"layout":"media_top","fields":[{"field":"field_file","look":"media_figure","region":"media","label":"hidden","settings":{"alt_field":"field_alt_text","caption_field":"field_caption","credit_field":"field_credit"}}]}'::jsonb),
        ('landing_page', 'full', 'trovato_page_builder',
         '{"fields":[{"field":"layout","label":"hidden"}]}'::jsonb)
    ) AS s (item_type, lens, plugin, config)
        ON s.item_type = l.item_type AND s.lens = l.lens
    WHERE (defaults || l.config) IS DISTINCT FROM (defaults || s.config);

    INSERT INTO site_lens_config (tenant_id, item_type, lens, config, changed)
    SELECT t.id, l.item_type, l.lens, l.config, l.changed
    FROM set_lens s
    JOIN lens_config l USING (item_type, lens)
    CROSS JOIN tenant t
    WHERE EXISTS (SELECT 1 FROM item_type_of(t.id, l.item_type));

    -- One of a type no site has too: a type made later is not drawn with it.
    UPDATE lens_config l SET superseded = TRUE, shipped = s.shipped
    FROM set_lens s
    WHERE l.item_type = s.item_type AND l.lens = s.lens AND NOT s.unsure;

    -- The weights of a type are copied as the set the site read. The kernel
    -- gives a weight an id of version 7.
    INSERT INTO site_search_field_config (tenant_id, item_type, field_name, id, weight)
    SELECT t.id, c.bundle, f.field_name, f.id, f.weight
    FROM (SELECT DISTINCT bundle FROM search_field_config) c
    CROSS JOIN tenant t
    CROSS JOIN LATERAL (
        SELECT ''::varchar AS field_name, gen_random_uuid() AS id, NULL::bpchar AS weight
        UNION ALL
        SELECT w.field_name, w.id, w.weight FROM search_field_config w WHERE w.bundle = c.bundle
    ) f
    WHERE EXISTS (SELECT 1 FROM item_type_of(t.id, c.bundle));

    UPDATE search_field_config c SET superseded = TRUE
    WHERE NOT (outside AND substr(c.id::text, 15, 1) <> '7');
END;
$$;

-- What is written to the shared tables from here on, a plugin's migration writes:
-- it is shipped, and takes the place of a row an operator had set.
CREATE FUNCTION shared_row_is_shipped() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        NEW.superseded := FALSE;
    ELSIF TG_TABLE_NAME = 'lens_config' THEN
        DELETE FROM lens_config l
        WHERE l.item_type = to_jsonb(NEW) ->> 'item_type' AND l.lens = to_jsonb(NEW) ->> 'lens'
          AND l.superseded;
    ELSE
        DELETE FROM search_field_config c
        WHERE c.bundle = to_jsonb(NEW) ->> 'bundle'
          AND c.field_name = to_jsonb(NEW) ->> 'field_name' AND c.superseded;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER shared_row_is_shipped BEFORE INSERT OR UPDATE OF config ON lens_config
    FOR EACH ROW EXECUTE FUNCTION shared_row_is_shipped();
CREATE TRIGGER shared_row_is_shipped BEFORE INSERT OR UPDATE OF weight ON search_field_config
    FOR EACH ROW EXECUTE FUNCTION shared_row_is_shipped();

-- ---------------------------------------------------------------------------
-- 3. The weights a site reads
-- ---------------------------------------------------------------------------

-- The search weights of the type `p_type` as the site `p_tenant` reads them (the
-- main site when null): its own set once it has one, else what is shipped.
CREATE FUNCTION search_weights_of(p_tenant UUID, p_type TEXT)
RETURNS TABLE (own BOOLEAN, id UUID, field_name TEXT, weight TEXT)
LANGUAGE sql STABLE AS $$
    SELECT TRUE, s.id, s.field_name::text, s.weight::text
    FROM site_search_field_config s
    WHERE s.tenant_id = COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
      AND s.item_type = p_type
      AND s.field_name <> ''
    UNION ALL
    SELECT FALSE, c.id, c.field_name::text, c.weight::text
    FROM search_field_config c
    WHERE c.bundle = p_type
      AND NOT c.superseded
      AND NOT EXISTS (
          SELECT 1 FROM site_search_field_config o
          WHERE o.tenant_id = COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
            AND o.item_type = p_type)
$$;

-- As 20270102074703_incompatible_item_types_per_site.sql has it, which this
-- replaces, but for the weights, which are those of the item's site.
CREATE OR REPLACE FUNCTION item_search_vector(p_id UUID, p_type TEXT, p_title TEXT, p_fields JSONB,
                                   p_tenant UUID DEFAULT NULL)
RETURNS tsvector
LANGUAGE plpgsql STABLE SET enable_seqscan TO 'off' AS $$
DECLARE
    site UUID := p_tenant;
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
    IF site IS NULL THEN
        SELECT tenant_id INTO site FROM item WHERE id = p_id;
    END IF;
    SELECT it.settings, k.searchable, k.name INTO type_settings, kind_searchable, kind_name
    FROM item_type_of(site, p_type) it
    LEFT JOIN item_kind k ON k.name = it.kind;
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

    SELECT comment_mode INTO item_comment_mode FROM item WHERE id = p_id;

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
$$;
