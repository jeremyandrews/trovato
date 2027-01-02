-- Renames an item type with the machine name `translation`, before the upgrade
-- to the release that adds the kernel's own type of that name, or where that
-- upgrade has stopped. UPGRADING.md, "Translations get an item type named
-- `translation`", says when and what to do after. Works on 0.107.0 and later.
-- It does the same for a type `profile`, the kernel's own from the release after:
-- UPGRADING.md, "Every account has a profile item".
--
-- A group type is named by the item type of its groups, so the group type of the
-- name is renamed with it: under another name its rules would reach none of its
-- groups, and a private one would be open to everybody. Where that cannot be
-- done the script stops, says why, and changes nothing. A type that an earlier
-- copy of this script renamed without its group type, or that a group type still
-- lists under the old name, is put right by running this one with the same names.
--
-- Put the old name, the new one and the site in the three SET LOCAL lines of a
-- copy, and run the copy once for each type to rename. Types of several sites
-- may get one new name, and then share its search weights, lenses and ingest
-- mappings, as they shared those of the old name: the first run writes them, and
-- the next leave them as they are.
--
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f rename-translation-type.sql
--
-- It is one transaction: it does all of it or nothing. `translation_items_test`
-- and `profile_items_upgrade_test` run it.
BEGIN;
-- The name the type has: `translation` or `profile`.
SET LOCAL rename.old = 'translation';
-- The type's new machine name: lower case letters, digits and underscores, at
-- most 32 characters, not in use. And whose type it is: '' for the main site's,
-- with every copy other sites have of it, or for the types of every site at once, or
-- the machine name of the site.
SET LOCAL rename.new = 'article_translation';
SET LOCAL rename.site = '';

DO $$
DECLARE
    old  CONSTANT TEXT := current_setting('rename.old');
    new  CONSTANT TEXT := current_setting('rename.new');
    of   CONSTANT TEXT := current_setting('rename.site');
    site UUID;  -- NULL: the main site's type, so every site's rows and copies
    n    BIGINT;
    -- `old` is the kernel's own type already, so no site's to rename. (0.107.0 has
    -- no kinds.)
    kernels CONSTANT BOOLEAN := EXISTS (
        SELECT 1 FROM item_type t WHERE type = old AND to_jsonb(t) ->> 'kind' <> 'content');
    old_here BOOLEAN;  -- the type has its old name here
    left_behind BOOLEAN;  -- it has the new one, and a group type has or lists the old one
    theirs UUID[];  -- the sites whose own group types go with the type renamed here
    m    BIGINT;
    whose TEXT;
    several BOOLEAN;
    waiting TEXT[];  -- the group types that go on listing the old name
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
    -- One that has the type under another new name keeps its group type for that. (No
    -- earlier copy renamed a type `profile`.)
    SELECT COALESCE(array_agg(t.id), '{}') INTO theirs FROM tenant t WHERE t.id = site OR (site IS NULL AND (old = 'profile' OR EXISTS (
        SELECT 1 FROM item_type WHERE type = new OR (type = old AND NOT kernels)
        UNION ALL
        SELECT 1 FROM site_item_type s WHERE s.tenant_id = t.id AND (s.type = new OR (s.type = old AND NOT kernels)))));
    old_here := NOT kernels AND (
        EXISTS (SELECT 1 FROM site_item_type WHERE type = old AND (site IS NULL OR tenant_id = site))
        OR (site IS NULL AND EXISTS (SELECT 1 FROM item_type WHERE type = old)));
    -- The group type of the name goes with the type, or the groups lose their
    -- rules. One of the network governs the groups of every site, so it goes with
    -- a site's type only where no other site has groups of the name.
    IF site IS NOT NULL
       AND EXISTS (SELECT 1 FROM group_type WHERE machine_name = old AND tenant_id IS NULL)
       AND ((NOT kernels AND EXISTS (SELECT 1 FROM site_item_type WHERE type = old AND tenant_id <> site))
            OR (NOT kernels AND EXISTS (SELECT 1 FROM item_type WHERE type = old))) THEN
        RAISE EXCEPTION 'the group type "%" is the network''s and governs the groups of other sites too: renamed for the site "%" alone, its groups there or those of the others would lose their rules', old, of
            USING HINT = 'Run this with nothing between the quotes of the site''s line: it gives the types of that name on every site the one new name, and the group type with them. Nothing was changed.';
    END IF;
    -- And it would come over the groups of a site that has a type of the new name.
    IF site IS NOT NULL
       AND EXISTS (SELECT 1 FROM group_type WHERE machine_name = old AND tenant_id IS NULL) THEN
        SELECT string_agg(w, ', ' ORDER BY w) INTO whose FROM (
            SELECT 'the main site' FROM item_type WHERE type = new
            UNION ALL
            SELECT 'the site "' || t.machine_name || '"' FROM site_item_type s
            JOIN tenant t ON t.id = s.tenant_id WHERE s.type = new AND s.tenant_id <> site) o(w);
        IF whose IS NOT NULL THEN
            RAISE EXCEPTION 'the group type "%" is the network''s and would govern the groups of a type "%" that is not the one renamed here, of %', old, new, whose
                USING HINT = 'Choose a new name that no other site has. Where an earlier copy of this script gave the types of several sites this name, and the group type was for all of them, run this one for the main site, with nothing between the quotes of the site''s line. Nothing was changed.';
        END IF;
    END IF;
    -- Nor can it go with one type where earlier copies gave the types it was for
    -- several names: groups of each have no group type now.
    SELECT string_agg(DISTINCT format('"%s" of %s', i.type, CASE WHEN t.is_main THEN 'the main site'
               ELSE format('the site "%s"', t.machine_name) END), ', '), bool_or(i.type <> new)
        INTO whose, several
        FROM group_type g
        JOIN item i ON i.tenant_id = COALESCE(g.tenant_id, i.tenant_id) AND i.type <> old
        JOIN (SELECT id, machine_name, id = '0193a5a0-0001-7000-8000-000000000001' FROM tenant) t(id, machine_name, is_main)
            ON t.id = i.tenant_id
        WHERE g.machine_name = old AND (g.tenant_id IS NULL OR g.tenant_id = ANY (theirs))
          AND EXISTS (SELECT 1 FROM group_relationship r WHERE r.group_id = i.id)
          AND NOT EXISTS (SELECT 1 FROM group_type o WHERE o.machine_name = i.type
                          AND (o.tenant_id IS NULL OR o.tenant_id = i.tenant_id));
    IF several THEN
        RAISE EXCEPTION 'the group type "%" can be renamed to "%" only, and there are groups with no group type of the types %', old, new, whose
            USING HINT = CASE old
                WHEN 'translation' THEN 'See to each of the other types first, as UPGRADING.md says under "Types renamed to several names", then run this again. Nothing was changed.'
                ELSE 'An earlier copy of this script renamed types named "translation" and left their group type behind. Put that right first, as UPGRADING.md says under "Translations get an item type named", then run this again. Nothing was changed.' END;
    END IF;
    -- An earlier copy of this script renamed the type, and left the group type, or
    -- the old name in what a group type holds: that alone is done, below.
    left_behind := NOT old_here
        AND (EXISTS (SELECT 1 FROM site_item_type WHERE type = new AND (site IS NULL OR tenant_id = site))
             OR (site IS NULL AND EXISTS (SELECT 1 FROM item_type WHERE type = new)))
        AND EXISTS (SELECT 1 FROM group_type
                    WHERE (tenant_id IS NULL OR tenant_id = ANY (theirs))
                      AND (machine_name = old
                           OR (config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', old))
                               -- The network's lists both names while another
                               -- site has a type of the old one.
                               AND (site IS NULL OR tenant_id = ANY (theirs)
                                    OR NOT config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', new))
                                    OR kernels
                                    OR NOT EXISTS (SELECT 1 FROM site_item_type WHERE type = old
                                                   UNION ALL SELECT 1 FROM item_type WHERE type = old)))));
    IF NOT old_here AND NOT left_behind THEN
        RAISE EXCEPTION 'there is no type "%" to rename here, and no group type left to put right', old;
    END IF;
    IF EXISTS (SELECT 1 FROM group_type
               WHERE machine_name = new AND (tenant_id IS NULL OR tenant_id = ANY (theirs)))
       AND (old_here OR EXISTS (SELECT 1 FROM group_type WHERE machine_name = old
                                AND (tenant_id IS NULL OR tenant_id = ANY (theirs)))) THEN
        RAISE EXCEPTION 'there is a group type named "%" already', new;
    END IF;
    UPDATE group_type SET machine_name = new
        WHERE machine_name = old AND (tenant_id IS NULL OR tenant_id = ANY (theirs));

    IF old_here THEN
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
            GET DIAGNOSTICS n = ROW_COUNT;
            -- Where every site has its own types already, those of the other sites are
            -- copies of it, and every item is renamed below.
            CREATE TEMP TABLE renamed_copies ON COMMIT DROP AS SELECT * FROM site_item_type WHERE type = old;
            UPDATE renamed_copies SET type = new;
            INSERT INTO site_item_type SELECT * FROM renamed_copies;
            GET DIAGNOSTICS m = ROW_COUNT;
            n := n + m;
        ELSE
            CREATE TEMP TABLE renamed ON COMMIT DROP AS
                SELECT * FROM site_item_type WHERE type = old AND tenant_id = site;
            UPDATE renamed SET type = new;
            INSERT INTO site_item_type SELECT * FROM renamed;
            GET DIAGNOSTICS n = ROW_COUNT;
        END IF;
        IF n = 0 THEN
            RAISE EXCEPTION 'there is no type "%" to rename here', old;
        END IF;
        UPDATE item SET type = new WHERE type = old AND (site IS NULL OR tenant_id = site);
        GET DIAGNOSTICS n = ROW_COUNT;
        UPDATE item_unique SET item_type = new
            WHERE item_type = old AND (site IS NULL OR tenant_id = site);
        -- Kept once for the install. For a site's type, where another site's has the
        -- new name already, what is written under it stays.
        UPDATE search_field_config SET bundle = new WHERE site IS NULL AND bundle = old;
        INSERT INTO search_field_config (id, bundle, field_name, weight)
            SELECT gen_random_uuid(), new, field_name, weight FROM search_field_config
            WHERE site IS NOT NULL AND bundle = old
            ON CONFLICT DO NOTHING;
        INSERT INTO lens_config (item_type, lens, config, changed)
            SELECT new, lens, config, changed FROM lens_config o WHERE item_type = old
              AND (site IS NULL OR NOT EXISTS (
                  SELECT 1 FROM lens_config n WHERE n.item_type = new AND n.lens = o.lens));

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
            DELETE FROM site_item_type WHERE type = old;
            DELETE FROM item_type WHERE type = old;
        ELSE
            DELETE FROM site_item_type WHERE type = old AND tenant_id = site;
        END IF;
        DELETE FROM lens_config WHERE item_type = old
            AND NOT EXISTS (SELECT 1 FROM site_item_type WHERE type = old)
            AND NOT EXISTS (SELECT 1 FROM item_type WHERE type = old);

        -- Where a site's copy of it came from, in a release that keeps that.
        IF to_regclass('template_origin') IS NOT NULL THEN
            IF site IS NULL THEN
                EXECUTE 'UPDATE template_origin SET template_id = $1
                         WHERE kind = ''item_type'' AND template_id = $2' USING new, old;
            ELSE
                EXECUTE 'DELETE FROM template_origin
                         WHERE kind = ''item_type'' AND template_id = $1 AND tenant_id = $2' USING old, site;
            END IF;
        END IF;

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
        -- (Where the upgrade has stopped later, a site's own listings are in their own table.)
        IF to_regclass('site_gather_query') IS NULL THEN
            UPDATE gather_query SET definition = jsonb_set(definition, '{item_type}', to_jsonb(new))
                WHERE definition ->> 'item_type' = old AND (site IS NULL OR tenant_id = site);
        ELSE
            UPDATE gather_query SET definition = jsonb_set(definition, '{item_type}', to_jsonb(new))
                WHERE definition ->> 'item_type' = old AND site IS NULL;
            UPDATE site_gather_query
                SET definition = jsonb_set(definition, '{item_type}', to_jsonb(new))
                WHERE definition ->> 'item_type' = old AND (site IS NULL OR tenant_id = site);
        END IF;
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
    END IF;

    -- What the group types hold. One of the network goes on listing the old name
    -- while another site has a type of it, or has items in its groups of a type it
    -- does not list, which an earlier copy of this script may have renamed: the new
    -- name comes beside it, or the groups here lose what they hold. One that lists
    -- both when the last such type is done keeps the new.
    SELECT string_agg(DISTINCT format('"%s" of the site "%s"', i.type, t.machine_name), ', '),
           array_agg(DISTINCT g.machine_name::text)
        INTO whose, waiting
        FROM group_type g
        JOIN item o ON o.type = g.machine_name
        JOIN group_relationship r ON r.group_id = o.id AND r.kind = 'content'
        JOIN item i ON i.id = r.target_id AND i.type NOT IN (old, new)
        JOIN tenant t ON t.id = i.tenant_id
        WHERE g.tenant_id IS NULL
          AND g.config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', old))
          AND NOT g.config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', i.type));
    IF whose IS NOT NULL THEN
        RAISE NOTICE 'group types go on listing "%" for the items in their groups of the types %: run this for each that was renamed from it, or take "%" off the list when none was', old, whose, old;
    END IF;
    UPDATE group_type SET config = jsonb_set(config, '{content_types}', (
            SELECT jsonb_agg(CASE WHEN v ->> 'item_type' = old
                THEN jsonb_set(v, '{item_type}', to_jsonb(new)) ELSE v END ORDER BY i)
            FROM jsonb_array_elements(config -> 'content_types') WITH ORDINALITY x(v, i)
            WHERE v ->> 'item_type' <> old
               OR NOT config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', new))))
        WHERE config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', old))
          AND (tenant_id IS NOT NULL OR machine_name <> ALL (COALESCE(waiting, '{}')))
          AND (tenant_id = ANY (theirs)
               OR (tenant_id IS NULL AND (site IS NULL OR kernels OR NOT EXISTS (
                   SELECT 1 FROM site_item_type WHERE type = old
                   UNION ALL SELECT 1 FROM item_type WHERE type = old))));
    UPDATE group_type SET config = jsonb_set(config, '{content_types}', (config -> 'content_types') || (
            SELECT jsonb_agg(jsonb_set(v, '{item_type}', to_jsonb(new)))
            FROM jsonb_array_elements(config -> 'content_types') x(v) WHERE v ->> 'item_type' = old))
        WHERE tenant_id IS NULL
          AND config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', old))
          AND NOT config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', new));
    IF left_behind THEN
        RAISE NOTICE 'the group types that had or listed "%" have "%" now, as the type has already', old, new;
        RETURN;
    END IF;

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
                     FROM doc_ingest_mapping WHERE item_type = $2
                     ON CONFLICT DO NOTHING' USING new, old;
            EXECUTE 'DELETE FROM doc_ingest_mapping WHERE item_type = $1
                     AND NOT EXISTS (SELECT 1 FROM site_item_type WHERE type = $1)
                     AND NOT EXISTS (SELECT 1 FROM item_type WHERE type = $1)' USING old;
        END IF;
    END IF;
    RAISE NOTICE 'the type "%" is now "%", with % items', old, new, n;
END;
$$;
COMMIT;
