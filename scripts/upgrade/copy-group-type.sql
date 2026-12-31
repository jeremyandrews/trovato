-- Gives an item type what the network's group types had for a type `translation`,
-- where an older copy of `rename-translation-type.sql` gave the types of several
-- sites several new names and left the group types behind: a copy of the group type
-- `translation` under the type's name, and its place beside `translation` wherever a
-- group type lists that. UPGRADING.md, "Types renamed to several names", says when.
-- Works on 0.107.0 and later.
--
-- Put the item type's name in the SET LOCAL line of a copy of this file, and run it
-- once for each name but one. The rename script, run for the last, takes the old name
-- away.
--
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f copy-group-type.sql
--
-- It is one transaction: it does all of it, or stops and changes nothing.
-- `profile_items_upgrade_test` runs it.
BEGIN;
SET LOCAL copy.new = 'article_translation';

DO $$
DECLARE
    new CONSTANT TEXT := current_setting('copy.new');
    made BIGINT;
    listed BIGINT;
BEGIN
    -- A name nothing has would leave the groups it was meant for with no rules.
    -- (0.107.0 has no kinds.)
    IF new IN ('translation', 'profile') OR NOT EXISTS (
        SELECT 1 FROM item_type t WHERE type = new AND COALESCE(to_jsonb(t) ->> 'kind', 'content') = 'content'
        UNION ALL
        SELECT 1 FROM site_item_type t WHERE type = new AND COALESCE(to_jsonb(t) ->> 'kind', 'content') = 'content') THEN
        RAISE EXCEPTION 'no site has a type of its own named "%"', new;
    END IF;
    INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id)
        SELECT new, label, config, created, changed, tenant_id
        FROM group_type WHERE machine_name = 'translation' AND tenant_id IS NULL
          AND NOT EXISTS (SELECT 1 FROM group_type WHERE machine_name = new);
    GET DIAGNOSTICS made = ROW_COUNT;
    UPDATE group_type SET config = jsonb_set(config, '{content_types}', (config -> 'content_types') || (
            SELECT jsonb_agg(jsonb_set(v, '{item_type}', to_jsonb(new)))
            FROM jsonb_array_elements(config -> 'content_types') x(v) WHERE v ->> 'item_type' = 'translation'))
        WHERE tenant_id IS NULL
          AND config -> 'content_types' @> '[{"item_type": "translation"}]'
          AND NOT config -> 'content_types' @> jsonb_build_array(jsonb_build_object('item_type', new));
    GET DIAGNOSTICS listed = ROW_COUNT;
    IF made + listed = 0 THEN
        RAISE EXCEPTION 'no group type of the network has or lists "translation" and not "%" too', new;
    END IF;
    RAISE NOTICE '"%" has % group type of its own, and is on the list of % more', new, made, listed;
END $$;
COMMIT;
