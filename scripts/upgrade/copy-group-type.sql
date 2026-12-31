-- Copies a group type of the network under another machine name, where an older
-- copy of `rename-translation-type.sql` gave the types of its groups several new
-- names. UPGRADING.md, "Types renamed to several names", says when. Works on
-- 0.107.0 and later.
--
-- Put the name the group type has and the copy's in the two SET LOCAL lines of a
-- copy of this file, and run it once for each name:
--
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f copy-group-type.sql
--
-- It is one transaction: it makes the copy, or stops and changes nothing.
-- `profile_items_upgrade_test` runs it.
BEGIN;
SET LOCAL copy.old = 'translation';
SET LOCAL copy.new = 'article_translation';

DO $$
DECLARE
    old CONSTANT TEXT := current_setting('copy.old');
    new CONSTANT TEXT := current_setting('copy.new');
BEGIN
    IF new !~ '^[a-z][a-z0-9_]{0,31}$' THEN
        RAISE EXCEPTION '"%" is no machine name: lower case letters, digits and underscores, at most 32 characters', new;
    END IF;
    IF EXISTS (SELECT 1 FROM group_type WHERE machine_name = new) THEN
        RAISE EXCEPTION 'there is a group type named "%" already', new;
    END IF;
    INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id)
    SELECT new, label, config, created, changed, tenant_id
    FROM group_type WHERE machine_name = old AND tenant_id IS NULL;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the network has no group type named "%"', old;
    END IF;
END $$;
COMMIT;
