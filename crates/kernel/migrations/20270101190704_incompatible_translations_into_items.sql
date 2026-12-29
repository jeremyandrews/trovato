-- Translations become items, 1 of 3: the checks, the functions and the
-- procedure (BG167, docs/design/translations-as-items.md).
--
-- After the three files the words of an item in one language are an item of
-- kind `translation` (20270101031612_translation_kind.sql) with a version, and
-- `item_translation` is a view of them. This file prepares the move, in one
-- transaction; `..._translations_into_items_move.sql` runs the procedure in
-- batches; `..._translations_into_items_checks.sql` checks that every word is
-- there and replaces the table by the view.
--
-- What this file does:
--
--   1. Stops the upgrade when a translation cannot be an item, naming the
--      first of them: a title of more than 255 characters, a language the site
--      does not have, the item's own language, a comment or a form submission
--      as the item. It reads the table, the translations of retired stage
--      copies and those inside undo records. It stops too at a view, foreign
--      key or other object of the site's own on the table, which would stop the
--      third file after every translation had moved. Nothing is changed then.
--   2. Makes the functions that turn a stored row into an item. An undo of a
--      publish from before this upgrade uses them too, so they stay.
--   3. Refuses writes to `item_translation` from here on, so that nothing is
--      written behind the move. The site is stopped meanwhile (UPGRADING.md).
--   4. Redefines `stage_retire_item_copies()`, which moved rows of the table.
--
-- The table is the translation plugin's. A site that never installed it has none,
-- so an empty one is made first, and the three files need no other case.
CREATE TABLE IF NOT EXISTS item_translation (
    item_id UUID NOT NULL,
    language VARCHAR(12) NOT NULL,
    title TEXT NOT NULL,
    fields JSONB NOT NULL,
    created BIGINT NOT NULL,
    changed BIGINT NOT NULL,
    PRIMARY KEY (item_id, language)
);
-- A site whose plugin is behind has not got these yet.
ALTER TABLE item_translation ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001';
ALTER TABLE item_translation ADD COLUMN IF NOT EXISTS machine_draft BOOLEAN NOT NULL DEFAULT FALSE;

-- ---------------------------------------------------------------------------
-- 1. What cannot be an item
-- ---------------------------------------------------------------------------

DO $$
DECLARE
    bad RECORD;
BEGIN
    SELECT w.*, i.kind, i.language AS own INTO bad
    FROM (
        SELECT 'a translation' AS what, 1 AS rank, t.item_id AS item, t.language::text AS language,
               t.title, NULL::uuid AS publish
        FROM item_translation t
        UNION ALL
        SELECT 'a translation of a retired stage copy', 2, c.original_id, c.language, c.title, NULL
        FROM stage_retired_copy_translation c
    ) w
    JOIN item i ON i.id = w.item
    WHERE i.kind IN (1, 3) OR length(w.title) > 255 OR w.language = i.language
       OR NOT EXISTS (SELECT 1 FROM language l WHERE l.id = w.language)
    ORDER BY w.rank, w.item, w.language LIMIT 1;
    IF NOT FOUND THEN
        -- The deleted items an undo would bring back, with the translations
        -- they had (`stage::undo::UndoEntry`). The item is in the record, not
        -- in the database. A publish that was undone is not undone again.
        SELECT 'a translation in the undo record of a stage publish' AS what, 3 AS rank,
               (d.kept -> 'row' ->> 'id')::uuid AS item, t.word ->> 'language' AS language,
               t.word ->> 'title' AS title, p.id AS publish,
               COALESCE((d.kept -> 'row' ->> 'kind')::int, 0) AS kind,
               d.kept -> 'row' ->> 'language' AS own
        INTO bad
        FROM stage_publish p
        CROSS JOIN LATERAL jsonb_array_elements(p.undo) AS e(entry)
        CROSS JOIN LATERAL (SELECT e.entry -> 'before') AS d(kept)
        CROSS JOIN LATERAL jsonb_array_elements(
            CASE WHEN jsonb_typeof(d.kept -> 'translations') = 'array'
                 THEN d.kept -> 'translations' ELSE '[]' END) AS t(word)
        WHERE p.undone_by IS NULL AND d.kept ->> 'entity' = 'item'
          AND (COALESCE((d.kept -> 'row' ->> 'kind')::int, 0) IN (1, 3)
               OR length(t.word ->> 'title') > 255
               OR t.word ->> 'language' = d.kept -> 'row' ->> 'language'
               OR NOT EXISTS (SELECT 1 FROM language l WHERE l.id = t.word ->> 'language'))
        ORDER BY p.started, p.id LIMIT 1;
    END IF;
    IF bad.what IS NOT NULL THEN
        RAISE EXCEPTION '% cannot become an item: item %, language "%": %',
            bad.what || CASE WHEN bad.publish IS NULL THEN ''
                               ELSE format(' (publish %s)', bad.publish) END,
            bad.item, bad.language,
            CASE WHEN bad.kind = 1 THEN 'the item is a comment, which is not translated'
                 WHEN bad.kind = 3 THEN 'the item is a form submission, which is not translated'
                 WHEN length(bad.title) > 255
                      THEN format('its title has %s characters, and a title has at most 255', length(bad.title))
                 WHEN bad.language = bad.own THEN 'the item is written in that language'
                 ELSE 'the site does not have that language' END
            USING ERRCODE = 'check_violation',
                  HINT = 'Nothing was changed by this step. UPGRADING.md, under "Translations are items", has the query that lists every such translation, and the repair for each.';
    END IF;
END;
$$;

-- What the third file could not drop the table under. Never by `CASCADE`: the
-- objects are the site's own.
DO $$
DECLARE
    objects TEXT;
BEGIN
    SELECT string_agg(DISTINCT pg_describe_object(d.classid, d.objid, d.objsubid), '; ') INTO objects
    FROM pg_depend d
    JOIN pg_class c ON c.oid = 'item_translation'::regclass
    JOIN pg_type t ON t.oid = c.reltype
    WHERE d.deptype = 'n'
      AND ((d.refclassid = 'pg_class'::regclass AND d.refobjid = c.oid)
           OR (d.refclassid = 'pg_type'::regclass AND d.refobjid IN (t.oid, t.typarray))
           OR (d.refclassid = 'pg_constraint'::regclass
               AND d.refobjid IN (SELECT k.oid FROM pg_constraint k WHERE k.conrelid = c.oid)));
    IF objects IS NOT NULL THEN
        RAISE EXCEPTION 'the table "item_translation" cannot become a view while these use it: %', objects
            USING ERRCODE = 'dependent_objects_still_exist',
                  HINT = 'Nothing was changed by this step. UPGRADING.md, under "Translations are items", has the query that lists them, and what to do with each.';
    END IF;
END;
$$;

-- ---------------------------------------------------------------------------
-- 2. A row becomes an item
-- ---------------------------------------------------------------------------

-- The type of the field `p_def` by its name alone. A type that takes no settings is
-- stored as `"TextLong"` or as `{"TextLong": null}` (the stock page type), and
-- one that takes some as `{"Text": {...}}`: the kernel reads all three.
CREATE FUNCTION translation_field_type(p_def JSONB) RETURNS TEXT
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE jsonb_typeof(p_def -> 'field_type')
        WHEN 'string' THEN p_def ->> 'field_type'
        WHEN 'object' THEN (SELECT min(k) FROM jsonb_object_keys(p_def -> 'field_type') k) END
$$;

-- How much of the field `p_def` a translation holds: `whole`, `title` (of a
-- link, whose address is the original's) or `shared`, nothing.
-- `content::translation::Part` is the same rule.
CREATE FUNCTION translation_part(p_def JSONB) RETURNS TEXT
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN p_def -> 'settings' -> 'translatable' = 'true' THEN 'whole'
        WHEN p_def -> 'settings' -> 'translatable' = 'false' THEN 'shared'
        WHEN translation_field_type(p_def) IN ('Text', 'TextLong', 'Compound', 'Blocks', 'PageBuilder')
             THEN 'whole'
        WHEN translation_field_type(p_def) = 'Link' THEN 'title'
        ELSE 'shared' END
$$;

-- The field definitions the site `p_tenant` has for its items of `p_type`: its
-- own type of the name first, as the kernel reads them.
CREATE FUNCTION translation_definitions(p_type TEXT, p_tenant UUID) RETURNS JSONB
LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN jsonb_typeof(d.fields) = 'array' THEN d.fields ELSE '[]' END
    FROM (SELECT COALESCE(
        (SELECT settings FROM site_item_type
         WHERE type = p_type AND tenant_id = p_tenant
           AND tenant_id <> '0193a5a0-0001-7000-8000-000000000001'),
        (SELECT settings FROM item_type WHERE type = p_type)) -> 'fields' AS fields) d
$$;

-- Whether a page shows the value a translation holds of the field `p_field`,
-- of an item of `p_type` on the site `p_tenant`: `content::translation::overlay`
-- lays a whole field over the original's, and one the type does not have.
-- Of a link whose title alone is translated it shows the title, which is no
-- file; and a name that starts with `_` is no field (`_words`, `_fields`), and
-- is not shown. The file rule asks it of each use by a translation (`access::files`), so it
-- is PL/pgSQL, whose plans are kept for the session: as SQL it took six times as long.
CREATE FUNCTION translation_shows(p_type TEXT, p_tenant UUID, p_field TEXT) RETURNS BOOLEAN
LANGUAGE plpgsql STABLE AS $$
DECLARE
    def JSONB;
BEGIN
    IF starts_with(p_field, '_') THEN
        RETURN FALSE;
    END IF;
    def := jsonb_path_query_first(translation_definitions(p_type, p_tenant),
        '$[*] ? (@.field_name == $name)', jsonb_build_object('name', p_field), true);
    RETURN def IS NULL OR translation_part(def) = 'whole';
END;
$$;

-- What a translation item holds of `p_words`, the `fields` of a stored row, of
-- an item that holds `p_original`. Every key is kept, but
--   * a shared field whose value is the original's is a copy, and is left out.
--     So is a link that is no object (a list of links) and equals it;
--   * a link that is the original's but for its title keeps the title alone,
--     under `_words`. An empty title is kept as one: the page shows none.
-- A shared value that differs is kept: the page shows it today.
CREATE FUNCTION translation_words(p_definitions JSONB, p_original JSONB, p_words JSONB)
RETURNS JSONB LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    def JSONB;
    name TEXT;
    part TEXT;
    words JSONB := p_words;
    links JSONB := '{}';
BEGIN
    -- Only an old import could have stored anything but an object. Nothing
    -- shows it; it is kept all the same.
    IF jsonb_typeof(words) IS DISTINCT FROM 'object' THEN
        RETURN CASE WHEN words IS NULL OR words = 'null' THEN '{}'
                    ELSE jsonb_build_object('_fields', words) END;
    END IF;
    FOR def IN SELECT * FROM jsonb_array_elements(p_definitions) LOOP
        name := def ->> 'field_name';
        CONTINUE WHEN name IS NULL OR NOT words ? name;
        part := translation_part(def);
        IF part = 'shared' AND words -> name IS NOT DISTINCT FROM p_original -> name THEN
            words := words - name;
        ELSIF part = 'title'
              AND jsonb_typeof(words -> name) = 'object'
              AND jsonb_typeof(p_original -> name) = 'object'
              AND (words -> name) - 'title' = (p_original -> name) - 'title'
              AND COALESCE(jsonb_typeof(words -> name -> 'title'), 'string') = 'string' THEN
            IF words -> name IS DISTINCT FROM p_original -> name OR words -> name ? 'title' THEN
                links := links || jsonb_build_object(name,
                    jsonb_build_object('title', COALESCE(words -> name ->> 'title', '')));
            END IF;
            words := words - name;
        ELSIF part = 'title' AND words -> name IS NOT DISTINCT FROM p_original -> name THEN
            words := words - name;
        END IF;
    END LOOP;
    IF links <> '{}' THEN
        words := words || jsonb_build_object('_words', links);
    END IF;
    RETURN words;
END;
$$;

-- An id of version 7, as the kernel's are: the time in milliseconds, then
-- random bits.
CREATE FUNCTION translation_new_id() RETURNS UUID LANGUAGE sql VOLATILE AS $$
    SELECT encode(set_bit(set_bit(overlay(
        uuid_send(gen_random_uuid())
        PLACING substring(int8send((extract(epoch FROM clock_timestamp()) * 1000)::bigint) FROM 3)
        FROM 1 FOR 6), 52, 1), 53, 1), 'hex')::uuid
$$;

-- The ids a value of a reference field names, as `references::ids_in` reads it.
CREATE FUNCTION translation_ids(v JSONB) RETURNS SETOF UUID
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    s TEXT;
BEGIN
    IF jsonb_typeof(v) = 'string' THEN
        s := lower(regexp_replace(v #>> '{}', '^\s*(urn:uuid:)?\{?|\}?\s*$', '', 'g'));
        IF s ~ '^([0-9a-f]{32}|[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12})$' THEN
            RETURN NEXT s::uuid;
        END IF;
    ELSIF jsonb_typeof(v) = 'array' THEN
        RETURN QUERY SELECT x.id FROM jsonb_array_elements(v) e, translation_ids(e) AS x(id);
    ELSIF jsonb_typeof(v) = 'object' AND (v ? 'target_id' OR v ? 'value') THEN
        RETURN QUERY SELECT x.id
            FROM translation_ids(CASE WHEN v ? 'target_id' THEN v -> 'target_id' ELSE v -> 'value' END) AS x(id);
    END IF;
END;
$$;

-- What the translation `p_id`, just written, refers to: `references::write`
-- for a translation, whose fields are its original's.
CREATE FUNCTION translation_references(p_id UUID, p_definitions JSONB) RETURNS VOID
LANGUAGE sql AS $$
    INSERT INTO item_reference (target_id, source_id, field, stage_id, source_live_published, tenant_id)
    SELECT DISTINCT t.id, w.id, r.field, w.stage_id,
           w.stage_id = '0193a5a0-0000-7000-8000-000000000001' AND w.status = 1, w.tenant_id
    FROM item w
    CROSS JOIN LATERAL (
        SELECT d ->> 'field_name' AS field,
               CASE WHEN translation_field_type(d) = 'File'
                    THEN (SELECT f.media_id FROM file_managed f
                          WHERE f.id = x.id AND f.tenant_id = w.tenant_id)
                    ELSE x.id END AS target
        FROM jsonb_array_elements(p_definitions) d
        CROSS JOIN LATERAL translation_ids(
            CASE WHEN translation_field_type(d) = 'Link'
                 THEN w.fields -> (d ->> 'field_name') -> 'target_item'
                 ELSE w.fields -> (d ->> 'field_name') END) AS x(id)
        WHERE w.fields ? (d ->> 'field_name')
          AND translation_field_type(d) IN ('Link', 'Media', 'File', 'RecordReference')
        UNION ALL
        SELECT e.key, f.media_id
        FROM jsonb_each(CASE WHEN w.fields::text ~ '/files/|local://' THEN w.fields ELSE '{}' END) e
        CROSS JOIN LATERAL jsonb_path_query(e.value, 'strict $.**') AS s(value)
        CROSS JOIN LATERAL (
            SELECT regexp_matches(s.value #>> '{}', 'local://([A-Za-z0-9/_.~-]*)', 'g')
            UNION ALL
            SELECT regexp_matches(s.value #>> '{}', '/files/([A-Za-z0-9/_.~-]*)', 'g')
        ) AS m(path)
        JOIN file_managed f ON (f.uri = 'local://' || m.path[1] OR f.public_path = '/files/' || m.path[1])
             AND f.tenant_id = w.tenant_id
        WHERE jsonb_typeof(s.value) = 'string' AND length(e.key) <= 64
    ) r
    JOIN item t ON t.id = r.target AND t.tenant_id = w.tenant_id
    WHERE w.id = p_id AND t.id <> w.id
    ON CONFLICT DO NOTHING
$$;

-- Make the words `p_words` (the `fields` of a stored row) and `p_title` of item
-- `p_item` in `p_language` an item, on the stage and site of its original, with
-- one version, dated `p_at`. The row kept no author, so it is the site's
-- `system` account; its own date is in the version's log line. Returns the
-- item's id, or NULL when `p_item` is not there.
CREATE FUNCTION translation_into_item(
    p_item UUID, p_language TEXT, p_title TEXT, p_words JSONB, p_created BIGINT, p_changed BIGINT,
    p_machine BOOLEAN, p_at BIGINT
) RETURNS UUID LANGUAGE plpgsql AS $$
DECLARE
    o RECORD;
    made UUID := translation_new_id();
    version UUID := translation_new_id();
    author UUID;
    definitions JSONB;
    words JSONB;
BEGIN
    SELECT type, tenant_id, stage_id, fields, author_id, retention_days INTO o
    FROM item WHERE id = p_item FOR NO KEY UPDATE;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    definitions := translation_definitions(o.type, o.tenant_id);
    words := translation_words(definitions, o.fields, p_words);
    SELECT id INTO author FROM users WHERE tenant_id = o.tenant_id AND service_kind = 'system';
    author := COALESCE(author, o.author_id);
    -- One statement: the item names its version, and the version its item.
    WITH item_made AS (
        INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed,
                          promote, sticky, fields, stage_id, language, item_group_id, tenant_id, host_id)
        VALUES (made, version, 'translation', p_title, author, 1, p_created, p_changed, 0, 0, words,
                o.stage_id, p_language, made, o.tenant_id, p_item)
    )
    INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                               tenant_id, retention_days, ai_generated)
    VALUES (version, made, author, p_title, 1, words, p_at,
            'Moved from the translations table. Last changed '
                || to_char(to_timestamp(p_changed) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI') || ' UTC.',
            o.tenant_id, o.retention_days, COALESCE(p_machine, FALSE));
    PERFORM translation_references(made, definitions);
    RETURN made;
END;
$$;

-- The check at commit that a translation is beside its original
-- (`20270101031612_translation_items.sql`), without a join: a site that had no
-- translation has no statistics of any, and the planner then read every
-- translation there was for each one that was made.
CREATE OR REPLACE FUNCTION item_translation_is_beside() RETURNS TRIGGER AS $$
DECLARE
    translation item;
    original item;
BEGIN
    IF NEW.kind = 8 THEN
        SELECT * INTO translation FROM item WHERE id = NEW.id;
        SELECT * INTO original FROM item WHERE id = translation.host_id;
    ELSE
        SELECT * INTO original FROM item WHERE id = NEW.id;
        SELECT * INTO translation FROM item
        WHERE kind = 8 AND host_id = original.id
          AND (stage_id, tenant_id) IS DISTINCT FROM (original.stage_id, original.tenant_id)
        LIMIT 1;
    END IF;
    -- Neither is there when the row went again in the same transaction.
    IF translation.id IS NOT NULL AND original.id IS NOT NULL
       AND (translation.stage_id, translation.tenant_id)
           IS DISTINCT FROM (original.stage_id, original.tenant_id) THEN
        RAISE EXCEPTION 'translation % is not on the stage and site of its original, item %',
            translation.id, original.id
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_translation_is_beside';
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

-- ---------------------------------------------------------------------------
-- 3. The table is only read from here on, and moved in batches
-- ---------------------------------------------------------------------------

CREATE FUNCTION item_translation_read_only() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'translations are items: "item_translation" is only read (% refused)', TG_OP
        USING HINT = 'Write a translation with the item API (save-translation, delete-translation), or on the translate screen.';
END;
$$;

CREATE TRIGGER item_translation_read_only BEFORE INSERT OR UPDATE OR DELETE ON item_translation
    FOR EACH STATEMENT EXECUTE FUNCTION item_translation_read_only();

-- Every row of the table whose item exists, `batch` at a time, each batch
-- committed on its own. A run that was stopped is run again: a row that is an
-- item already is walked past. A row whose item is gone is left; the third
-- file deletes it with the table.
CREATE PROCEDURE translations_into_items(batch INT) LANGUAGE plpgsql AS $$
DECLARE
    after_item UUID := '00000000-0000-0000-0000-000000000000';
    after_language TEXT := '';
    last RECORD;
BEGIN
    LOOP
        SELECT b.item_id, b.language INTO last FROM (
            SELECT t.item_id, t.language FROM item_translation t
            WHERE (t.item_id, t.language) > (after_item, after_language)
            ORDER BY t.item_id, t.language LIMIT batch
        ) b ORDER BY b.item_id DESC, b.language DESC LIMIT 1;
        EXIT WHEN NOT FOUND;
        PERFORM translation_into_item(t.item_id, t.language, t.title, t.fields, t.created, t.changed,
                                      t.machine_draft, extract(epoch FROM clock_timestamp())::bigint)
        FROM item_translation t
        WHERE (t.item_id, t.language) > (after_item, after_language)
          AND (t.item_id, t.language) <= (last.item_id, last.language)
          AND NOT EXISTS (SELECT 1 FROM item i
                          WHERE i.kind = 8 AND i.host_id = t.item_id AND i.language = t.language);
        COMMIT;
        IF after_language = '' THEN
            -- From here on the planner knows that `item` holds translations.
            ANALYZE item;
        END IF;
        after_item := last.item_id;
        after_language := last.language;
    END LOOP;
    -- For the first pages after the upgrade.
    ANALYZE item, item_revision, item_reference;
END;
$$;

-- ---------------------------------------------------------------------------
-- 4. A stage that is converted late
-- ---------------------------------------------------------------------------

-- What an old copy's translation was besides its words: whether readers saw it,
-- and every version it had. NULL for one set aside before translations were
-- items.
ALTER TABLE stage_retired_copy_translation
    ADD COLUMN status SMALLINT NOT NULL DEFAULT 1,
    ADD COLUMN versions JSONB;

DO $$
DECLARE
    body TEXT := pg_get_functiondef('stage_retire_item_copies(uuid)'::regprocedure);
    old CONSTANT TEXT := substring(body FROM
        '        IF to_regclass\(''item_translation''\) IS NOT NULL THEN.*?DELETE FROM item_translation[^;]*;\s*END IF;');
BEGIN
    IF old IS NULL THEN
        RAISE EXCEPTION 'stage_retire_item_copies() is not the function this upgrade changes';
    END IF;
    -- Its translations are items now, and would go with the copy.
    EXECUTE replace(body, old, $new$        INSERT INTO stage_retired_copy_translation
            (copy_id, original_id, stage_id, language, title, fields, created, changed, status, versions)
        SELECT c.id, original, c.stage_id, t.language, t.title, t.fields, t.created, t.changed, t.status,
               (SELECT jsonb_agg(to_jsonb(v) ORDER BY v.created, v.id)
                FROM item_revision v WHERE v.item_id = t.id)
        FROM item t WHERE t.kind = 8 AND t.host_id = c.id
        ON CONFLICT (copy_id, language) DO NOTHING;
        GET DIAGNOSTICS moved = ROW_COUNT;
        n_translations := n_translations + moved;$new$);
END;
$$;
