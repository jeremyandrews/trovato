-- Renames an item type with the machine name `translation`, before the upgrade
-- to the release that adds the kernel's own type of that name, or where that
-- upgrade has stopped. UPGRADING.md, "Translations get an item type named
-- `translation`", says when and what to do after. Works on 0.107.0 and later.
-- It does the same for a type `profile`, the kernel's own from the release after:
-- UPGRADING.md, "Every account has a profile item".
--
-- Put the old name, the new one and the site in the three SET LOCAL lines of a
-- copy, and run the copy once for each type to rename:
--
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f rename-translation-type.sql
--
-- It is one transaction: it does all of it or nothing. `translation_items_test`
-- and
-- `profile_items_test` run it.
BEGIN;
-- The name the type has: `translation` or `profile`.
SET LOCAL rename.old = 'translation';
-- The type's new machine name: lower case letters, digits and underscores, at
-- most 32 characters, not in use. And whose type it is: '' for the network's,
-- or the machine name of the site.
SET LOCAL rename.new = 'article_translation';
SET LOCAL rename.site = '';

DO $$
DECLARE
    old  CONSTANT TEXT := current_setting('rename.old');
    new  CONSTANT TEXT := current_setting('rename.new');
    of   CONSTANT TEXT := current_setting('rename.site');
    site UUID;  -- NULL: the network's type, so every site's rows
    n    BIGINT;
BEGIN
    IF old NOT IN ('translation', 'profile') THEN
        RAISE EXCEPTION 'this renames a type named "translation" or "profile", not "%"', old;
    END IF;
    IF new !~ '^[a-z][a-z0-9_]{0,31}$' OR new IN ('any', 'own', 'content', 'comment', 'menu_link', 'translation', 'profile', old) THEN
        RAISE EXCEPTION 'choose another name than "%"', new;
    END IF;
    IF of <> '' THEN
        SELECT id INTO STRICT site FROM tenant WHERE machine_name = of;
    END IF;
    IF EXISTS (SELECT 1 FROM item_type WHERE type = new)
       OR EXISTS (SELECT 1 FROM site_item_type
                  WHERE type = new AND (site IS NULL OR tenant_id = site)) THEN
        RAISE EXCEPTION 'there is a type named "%" already', new;
    END IF;

    -- The type under its new name, then its items, then the old name goes. A
    -- type with items cannot be renamed in place, nor deleted.
    IF site IS NULL THEN
        CREATE TEMP TABLE renamed ON COMMIT DROP AS SELECT * FROM item_type WHERE type = old;
        UPDATE renamed SET type = new;
        INSERT INTO item_type SELECT * FROM renamed;
    ELSE
        CREATE TEMP TABLE renamed ON COMMIT DROP AS
            SELECT * FROM site_item_type WHERE type = old AND tenant_id = site;
        UPDATE renamed SET type = new;
        INSERT INTO site_item_type SELECT * FROM renamed;
    END IF;
    GET DIAGNOSTICS n = ROW_COUNT;
    IF n <> 1 THEN
        RAISE EXCEPTION 'there is no type "%" to rename here', old;
    END IF;
    UPDATE item SET type = new WHERE type = old AND (site IS NULL OR tenant_id = site);
    GET DIAGNOSTICS n = ROW_COUNT;
    UPDATE item_unique SET item_type = new
        WHERE item_type = old AND (site IS NULL OR tenant_id = site);
    UPDATE search_field_config SET bundle = new WHERE site IS NULL AND bundle = old;
    INSERT INTO lens_config (item_type, lens, config, changed)
        SELECT new, lens, config, changed FROM lens_config WHERE item_type = old;

    -- What a role may do with it: the new name starts with no grant of its own
    -- and takes the old one's, before the old type goes, which would take the
    -- `system` role's with it.
    DELETE FROM role_permissions p USING roles r
        WHERE r.id = p.role_id AND (site IS NULL OR r.tenant_id = site)
          AND (p.permission ~ ('^(view|create|edit|delete|clone) ' || new || ' content$')
               OR p.permission ~ ('^(view|edit|delete) own ' || new || '$')
               OR p.permission ~ ('^(view|edit) field ' || new || ' '));
    UPDATE role_permissions p
        SET permission = regexp_replace(p.permission, ' ' || old || '( |$)', ' ' || new || '\1')
        FROM roles r
        WHERE r.id = p.role_id AND (site IS NULL OR r.tenant_id = site)
          AND (p.permission ~ ('^(view|create|edit|delete|clone) ' || old || ' content$')
               OR p.permission ~ ('^(view|edit|delete) own ' || old || '$')
               OR p.permission ~ ('^(view|edit) field ' || old || ' '));

    IF site IS NULL THEN
        DELETE FROM item_type WHERE type = old;
    ELSE
        DELETE FROM site_item_type WHERE type = old AND tenant_id = site;
    END IF;
    DELETE FROM lens_config WHERE item_type = old
        AND NOT EXISTS (SELECT 1 FROM site_item_type WHERE type = old);

    -- Fields of any type that refer to items of it.
    UPDATE item_type t SET settings = jsonb_set(t.settings, '{fields}', (
            SELECT jsonb_agg(CASE WHEN f #>> '{field_type,RecordReference}' = old
                THEN jsonb_set(f, '{field_type,RecordReference}', to_jsonb(new)) ELSE f END ORDER BY i)
            FROM jsonb_array_elements(t.settings -> 'fields') WITH ORDINALITY x(f, i)))
        WHERE site IS NULL
          AND t.settings @> jsonb_build_object('fields', jsonb_build_array(
              jsonb_build_object('field_type', jsonb_build_object('RecordReference', old))));
    UPDATE site_item_type t SET settings = jsonb_set(t.settings, '{fields}', (
            SELECT jsonb_agg(CASE WHEN f #>> '{field_type,RecordReference}' = old
                THEN jsonb_set(f, '{field_type,RecordReference}', to_jsonb(new)) ELSE f END ORDER BY i)
            FROM jsonb_array_elements(t.settings -> 'fields') WITH ORDINALITY x(f, i)))
        WHERE (site IS NULL OR t.tenant_id = site)
          AND t.settings @> jsonb_build_object('fields', jsonb_build_array(
              jsonb_build_object('field_type', jsonb_build_object('RecordReference', old))));

    -- Listings of the type, tiles shown on its pages, groups that hold it.
    UPDATE gather_query SET definition = jsonb_set(definition, '{item_type}', to_jsonb(new))
        WHERE definition ->> 'item_type' = old AND (site IS NULL OR tenant_id = site);
    -- (Where the upgrade has stopped later, a tile's rules are its placement's.)
    IF to_regclass('tile') IS NOT NULL THEN
        UPDATE tile SET visibility = jsonb_set(visibility, '{item_types}', (
                SELECT jsonb_agg(CASE WHEN v = to_jsonb(old) THEN to_jsonb(new) ELSE v END ORDER BY i)
                FROM jsonb_array_elements(visibility -> 'item_types') WITH ORDINALITY x(v, i)))
            WHERE visibility -> 'item_types' @> to_jsonb(ARRAY[old]) AND (site IS NULL OR tenant_id = site);
    ELSE
        UPDATE tile_placement SET conditions = jsonb_set(conditions, '{item_types}', (
                SELECT jsonb_agg(CASE WHEN v = to_jsonb(old) THEN to_jsonb(new) ELSE v END ORDER BY i)
                FROM jsonb_array_elements(conditions -> 'item_types') WITH ORDINALITY x(v, i)))
            WHERE conditions -> 'item_types' @> to_jsonb(ARRAY[old]) AND (site IS NULL OR tenant_id = site);
    END IF;
    UPDATE group_type SET config = jsonb_set(config, '{content_types}', (
            SELECT jsonb_agg(CASE WHEN v ->> 'item_type' = old
                THEN jsonb_set(v, '{item_type}', to_jsonb(new)) ELSE v END ORDER BY i)
            FROM jsonb_array_elements(config -> 'content_types') WITH ORDINALITY x(v, i)))
        WHERE config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', old))
          AND (site IS NULL OR tenant_id = site);

    -- The pattern of its addresses and its weight in search.
    UPDATE site_config SET value = (value - old) || jsonb_build_object(new, value -> old)
        WHERE key = 'pathauto_patterns' AND value ? old AND (site IS NULL OR tenant_id = site);
    UPDATE site_config SET value = jsonb_set(value, '{type_boosts}',
            ((value -> 'type_boosts') - old) || jsonb_build_object(new, value -> 'type_boosts' -> old))
        WHERE key = 'search' AND value -> 'type_boosts' ? old AND (site IS NULL OR tenant_id = site);

    -- The document ingest plugin, where it is installed.
    IF to_regclass('doc_ingest_mapping') IS NOT NULL THEN
        IF site IS NULL THEN
            EXECUTE 'UPDATE doc_ingest_mapping SET item_type = $1 WHERE item_type = $2' USING new, old;
        ELSE
            EXECUTE 'INSERT INTO doc_ingest_mapping (item_type, source_field, target_field, enabled)
                     SELECT $1, source_field, target_field, enabled
                     FROM doc_ingest_mapping WHERE item_type = $2' USING new, old;
            EXECUTE 'DELETE FROM doc_ingest_mapping WHERE item_type = $1
                     AND NOT EXISTS (SELECT 1 FROM site_item_type WHERE type = $1)' USING old;
        END IF;
    END IF;
    RAISE NOTICE 'the type "%" is now "%", with % items', old, new, n;
END;
$$;
COMMIT;
