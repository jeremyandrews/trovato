-- Gives an item type what the network's group types have for a type `translation`,
-- where an earlier copy of `rename-translation-type.sql` gave the types of several
-- sites several new names and left the group types behind: a copy of the group type
-- `translation` under the type's name, and its place beside `translation` wherever a
-- group type of the network lists that. UPGRADING.md, "Types renamed to several
-- names", says when. Works on 0.107.0 and later, until the upgrade that gives each site
-- its own group types: from then on `rename-translation-type.sql` does it for each site,
-- and this stops and says so.
--
-- Put the item type's name in the second SET LOCAL line of a copy of this file, and
-- run it as those notes say. The first line stays as it is, except for a name that was
-- forgotten until `translation` was gone: then it is the name the rename gave last.
--
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f copy-group-type.sql
--
-- It is one transaction: it does all of it, or stops and changes nothing.
-- `profile_items_upgrade_test` runs it.
BEGIN;
SET LOCAL copy.old = 'translation';
SET LOCAL copy.new = 'article_translation';

DO $$
DECLARE
    old CONSTANT TEXT := current_setting('copy.old');
    new CONSTANT TEXT := current_setting('copy.new');
    made BIGINT;
    own  BOOLEAN;  -- a site has a group type of the new name for itself
    main CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    main_left BOOLEAN;  -- the main site has the type and can have no copy
    listed BIGINT;
    whose TEXT;
BEGIN
    IF to_regproc('group_types_of') IS NOT NULL THEN
        RAISE EXCEPTION 'each site has its own group types now, so none is copied: run rename-translation-type.sql for each site, with its new name';
    END IF;
    -- What a type `profile` had is for its own rename to move.
    IF old = 'profile' THEN
        RAISE EXCEPTION 'this copies from "translation", or from the name it was renamed to, not from "%"', old;
    END IF;
    -- A name nothing has would leave the groups it was meant for with no rules.
    -- (0.107.0 has no kinds.)
    SELECT string_agg(w, ', ' ORDER BY w) INTO whose FROM (
        SELECT 'the main site' FROM item_type t
            WHERE type = new AND COALESCE(to_jsonb(t) ->> 'kind', 'content') = 'content'
        UNION ALL
        SELECT 'the site "' || s.machine_name || '"' FROM site_item_type t JOIN tenant s ON s.id = t.tenant_id
            WHERE t.type = new AND COALESCE(to_jsonb(t) ->> 'kind', 'content') = 'content') o(w);
    IF new IN ('translation', 'profile') THEN
        RAISE EXCEPTION '"%" is the name of a type of the kernel''s own', new;
    END IF;
    IF whose IS NULL THEN
        RAISE EXCEPTION 'no site has a type of its own named "%"', new;
    END IF;
    -- Then the network can have none of that name, and each other site with the type
    -- gets a copy for itself.
    own := EXISTS (SELECT 1 FROM group_type WHERE machine_name = new AND tenant_id IS NOT NULL);
    -- Not the main site, which reads group types of the network alone.
    main_left := own AND EXISTS (SELECT 1 FROM group_type WHERE machine_name = old AND tenant_id IS NULL)
       AND EXISTS (SELECT 1 FROM item_type WHERE type = new
                   UNION ALL
                   SELECT 1 FROM site_item_type WHERE type = new AND tenant_id = main);
    -- Stop before any copy is made, while there is one site to come to terms with.
    IF main_left AND EXISTS (SELECT 1 FROM item i JOIN group_relationship r ON r.group_id = i.id
                             WHERE i.type = new AND i.tenant_id = main) THEN
        RAISE EXCEPTION 'a site has a group type "%" of its own, so the main site can have none for its groups of that type, which have no rules: what is private in them is open', new
            USING HINT = format('A name has one group type for the network, or one for each site but the main one. To have one for all, write down the config of every row "%s" of the table group_type, delete those rows, which leaves the groups and their members, and run this again at once: all groups of the type then follow the rules of "%s", its visibility and roles too. Add to the config of the new row the content types that only a deleted one listed, or items of those are open; the query of UPGRADING.md for the name "translation" prints them. Nothing was changed.', new, old);
    END IF;
    UPDATE group_type SET config = jsonb_set(config, '{content_types}', (config -> 'content_types') || (
            SELECT jsonb_agg(jsonb_set(v, '{item_type}', to_jsonb(new)))
            FROM jsonb_array_elements(config -> 'content_types') x(v) WHERE v ->> 'item_type' = old))
        WHERE tenant_id IS NULL
          AND config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', old))
          AND NOT config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', new));
    GET DIAGNOSTICS listed = ROW_COUNT;
    INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id)
        SELECT new, g.label, g.config, g.created, g.changed, s.id
        FROM group_type g
        JOIN (SELECT NULL::uuid WHERE NOT own
              UNION ALL
              SELECT t.id FROM tenant t WHERE own AND t.id <> main AND EXISTS (
                  SELECT 1 FROM site_item_type i WHERE i.tenant_id = t.id AND i.type = new
                  UNION ALL
                  SELECT 1 FROM item_type i WHERE i.type = new
                      AND COALESCE(to_jsonb(i) ->> 'template', 'false') = 'false')) s(id)
            ON NOT EXISTS (SELECT 1 FROM group_type o WHERE o.machine_name = new
                           AND (o.tenant_id IS NULL OR o.tenant_id = s.id))
        WHERE g.machine_name = old AND g.tenant_id IS NULL;
    GET DIAGNOSTICS made = ROW_COUNT;
    IF made + listed = 0 AND NOT (own AND EXISTS (SELECT 1 FROM group_type WHERE machine_name = old AND tenant_id IS NULL)) THEN
        RAISE EXCEPTION 'no group type of the network has or lists "%" and not "%" too', old, new;
    ELSIF made + listed = 0 THEN
        RAISE EXCEPTION 'every site that can have a group type "%" for itself has one, and no list lacks it', new;
    END IF;
    IF made > 0 AND own THEN
        RAISE NOTICE 'a site has a group type "%" of its own, so % other(s) with the type got one each', new, made;
    ELSIF made > 0 THEN
        RAISE NOTICE 'the group type "%" governs every item of that type now, on %', new, whose;
    END IF;
    IF listed > 0 THEN
        RAISE NOTICE 'group types that list "%" beside "%" now: %', new, old, listed;
    END IF;
    IF main_left THEN
        RAISE WARNING 'the main site has a type "%" too, with no groups in use, and has no group type for it: a site has one of the name for itself', new;
    END IF;
END $$;
COMMIT;
