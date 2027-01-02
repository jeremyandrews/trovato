-- BG57s9: every site has its own stages, 4 of 4: from here on a row names Live or a
-- stage of its own site, and the database refuses any other.
--
-- trovato:contract 0.107.0: no release reads these but the files beside it

-- Nobody writes meanwhile, and no save is half way.
SELECT stage_tables_lock(
    ARRAY['item', 'item_revision', 'item_reference', 'item_unique', 'url_alias', 'file_managed',
          'stage_item_revision', 'stage_deletion', 'config_stage_association',
          'stage_retired_copy_translation', 'category', 'category_tag', 'stage_config', 'tenant'], '{}');

-- A site the release before made since the first file has what that file gave the others:
-- the three permissions, a copy of each stage the workflow names, and of the network's
-- default, which an operator may have changed meanwhile.
INSERT INTO role_permissions (role_id, permission)
SELECT r.id, p.permission
FROM roles r
CROSS JOIN (VALUES ('administer site stages'), ('use stages'), ('publish stages')) AS p (permission)
WHERE r.tenant_id <> '0193a5a0-0001-7000-8000-000000000001' AND r.machine_name = 'owner'
  AND NOT EXISTS (SELECT 1 FROM role_permissions h WHERE h.role_id = r.id
                  AND h.permission IN ('administer site stages', 'use stages', 'publish stages'))
ON CONFLICT DO NOTHING;
SELECT site_stage_copy(t.id, s.id) FROM tenant t CROSS JOIN (
    SELECT id FROM editorial_stages() AS e(id)
    UNION SELECT tag_id FROM stage_config WHERE is_default) s
WHERE t.id <> '0193a5a0-0001-7000-8000-000000000001';
UPDATE site_stage s SET is_default = FALSE
WHERE is_default AND NOT EXISTS (SELECT 1 FROM stage_config c WHERE c.tag_id = s.copied_from AND c.is_default);
UPDATE site_stage s SET is_default = TRUE FROM stage_config c
WHERE c.tag_id = s.copied_from AND c.is_default AND NOT s.is_default;

-- What a save that was under way when the second file passed left behind.
DO $$
DECLARE
    c RECORD;
    ids UUID[];
BEGIN
    FOR c IN SELECT tag_id AS own, copied_from AS shared, tenant_id AS site FROM site_stage
             WHERE copied_from IS NOT NULL ORDER BY tenant_id, copied_from LOOP
        SELECT array_agg(id) INTO ids FROM (
            SELECT id FROM item WHERE stage_id = c.shared AND tenant_id = c.site
            UNION SELECT i.id FROM stage_item_revision p JOIN item i ON i.id = p.item_id
                  WHERE p.stage_id = c.shared AND i.tenant_id = c.site) i;
        IF ids IS NOT NULL THEN
            CALL stage_items_move(c.shared, c.own, ids);
        END IF;
        CALL stage_leftovers_move(c.shared, c.own, c.site);
    END LOOP;
    UPDATE item_revision r SET stage_id = s.tag_id
    FROM stage_version_late v, site_stage s, item i
    WHERE r.id = v.id AND i.id = r.item_id AND s.copied_from = r.stage_id AND s.tenant_id = i.tenant_id;
END;
$$;

-- For a table whose rows name their site and their stage.
CREATE OR REPLACE FUNCTION stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT stage_is_open_to(NEW.stage_id, NEW.tenant_id) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

-- The release before this one gives new content of every site the main site's
-- default. That one stage, on another site's new item, means the site's own
-- default.
CREATE OR REPLACE FUNCTION item_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF stage_is_open_to(NEW.stage_id, NEW.tenant_id) THEN
        RETURN NEW;
    END IF;
    IF TG_OP = 'INSERT'
       AND EXISTS (SELECT 1 FROM stage_config WHERE tag_id = NEW.stage_id AND is_default) THEN
        NEW.stage_id := default_stage_of(NEW.tenant_id);
        RETURN NEW;
    END IF;
    PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION file_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT stage_is_open_to(NEW.media_stage_id, NEW.tenant_id) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION pending_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM item i WHERE i.id = NEW.item_id
               AND NOT stage_is_open_to(NEW.stage_id, i.tenant_id)) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION config_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM config_revision r WHERE r.id = NEW.target_revision_id
               AND NOT stage_is_open_to(NEW.stage_id, r.tenant_id)) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION retired_copy_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM item i WHERE i.id = NEW.original_id
               AND NOT stage_is_open_to(NEW.stage_id, i.tenant_id)) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION deletion_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    site UUID := stage_entity_site(NEW.entity_type, NEW.entity_id);
BEGIN
    IF site IS NOT NULL AND NOT stage_is_open_to(NEW.stage_id, site) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION alias_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT stage_is_open_to(NEW.stage_id, NEW.tenant_id) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

-- By its item's site, as in the first file.
CREATE OR REPLACE FUNCTION version_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT stage_is_open_to(NEW.stage_id,
           COALESCE((SELECT tenant_id FROM item WHERE id = NEW.item_id), NEW.tenant_id)) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

-- A version is never changed but for its author, when an account goes, and for its
-- stage, when that becomes its site's copy.
CREATE OR REPLACE FUNCTION prevent_item_revision_update() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.author_id <> NEW.author_id
       AND (to_jsonb(NEW) - 'author_id') = (to_jsonb(OLD) - 'author_id')
       AND (
            NEW.author_id = '00000000-0000-0000-0000-000000000000'::uuid
            OR EXISTS (SELECT 1 FROM users WHERE id = NEW.author_id AND service_kind = 'deleted')
       )
    THEN
        RETURN NEW;
    END IF;

    IF OLD.stage_id <> NEW.stage_id
       AND (to_jsonb(NEW) - 'stage_id') = (to_jsonb(OLD) - 'stage_id')
       AND EXISTS (SELECT 1 FROM site_stage s JOIN item i ON i.tenant_id = s.tenant_id
                   WHERE s.tag_id = NEW.stage_id AND s.copied_from = OLD.stage_id
                     AND i.id = NEW.item_id)
    THEN
        RETURN NEW;
    END IF;

    RAISE EXCEPTION 'item_revision rows are immutable: the only permitted update is reattributing author_id when the author''s account is deleted';
END;
$$;

DROP PROCEDURE stages_to_their_sites(INT);
DROP PROCEDURE stage_leftovers_move(UUID, UUID, UUID);
DROP PROCEDURE stage_items_move(UUID, UUID, UUID[]);
DROP PROCEDURE stage_deletions_move(UUID, UUID, TEXT[], TEXT[]);
DROP PROCEDURE stage_aliases_move(UUID, UUID[]);
DROP FUNCTION site_stage_for(UUID, UUID, TEXT);
DROP FUNCTION site_stage_copy(UUID, UUID);
DROP FUNCTION stage_still_has(UUID, UUID);
DROP FUNCTION copied_stage_name(UUID, TEXT);
DROP FUNCTION free_stage_slug(UUID, TEXT);
DROP FUNCTION editorial_stages();
DROP FUNCTION json_list(JSONB);
DROP FUNCTION stage_move_waits(INT, TIMESTAMPTZ, TIMESTAMPTZ, TEXT);
DROP FUNCTION stage_tables_lock(TEXT[], TEXT[]);
DROP FUNCTION stage_tables_ask(TEXT[], TEXT[], TEXT, INT);
DROP FUNCTION stage_processes(INT[]);
DROP FUNCTION stage_lock_holders(TEXT[], TEXT[]);
DROP TABLE stage_version_late;
