-- BG57s9: every site has its own stages, 1 of 4.
--
-- Live stays one stage for everyone. Every other stage belongs to one site, the
-- main site included, and is named by `category_tag.tenant_id`, which every
-- stage had as the main site's until now. What a site's own stage has beside
-- that is in `site_stage`, so that `stage_config` keeps meaning what it means to
-- the release before this one, which runs beside this database during an
-- upgrade and after a rollback:
--
--   * `stage_config.machine_name` stays unique over the install. A site's stage
--     has a generated one there; the name its people gave it is `local_name`.
--   * `stage_config.is_default` stays the main site's default. A site's own
--     default is `site_stage.is_default`.
--
-- Until now the network's stages held the content of every site. Each site gets a
-- copy of each one it has anything in, and what it has there moves to the copy:
--
--   1. This file: the tables, the copies, and what a write into a network stage
--      means while the upgrade runs.
--   2. What each site has in a network stage moves to its copy, in batches.
--   3. The publish records: a record of several sites becomes one for each.
--   4. From then on a row names Live or a stage of its own site, and nothing else
--      is stored.
--
-- The release before goes on serving until the fourth file is through. It knows
-- the network's stages alone, and saves into them. Nothing it saves may fail, and
-- nothing may be left behind. So, until the fourth file:
--
--   * What an item holds (its translations, addresses, references, unique values,
--     pending changes and versions) is on the network's stage as long as the item,
--     or its pending change, is, and moves with it in one transaction that holds
--     the item's row, as every save of it does.
--   * Anything else a site writes into a network stage goes to the site's copy,
--     which is made when the site has none yet.

-- Every table a trigger below goes on, taken together: a save that holds one and
-- waits for the next would otherwise wait for this file, and it for the save.
DO $$
BEGIN
    PERFORM set_config('lock_timeout', '700ms', true);
    LOOP
        BEGIN
            LOCK TABLE item, item_revision, item_reference, item_unique, url_alias, file_managed,
                stage_item_revision, stage_deletion, config_stage_association,
                stage_retired_copy_translation, category, category_tag, stage_config, tenant
                IN SHARE ROW EXCLUSIVE MODE;
            LOCK TABLE stage_publish IN ACCESS EXCLUSIVE MODE;
            EXIT;
        EXCEPTION WHEN lock_not_available OR deadlock_detected THEN
            PERFORM pg_sleep(0.1);
        END;
    END LOOP;
    PERFORM set_config('lock_timeout', '0', true);
END;
$$;

-- ---------------------------------------------------------------------------
-- A site's own stages
-- ---------------------------------------------------------------------------

CREATE TABLE site_stage (
    tag_id UUID PRIMARY KEY REFERENCES category_tag (id) ON DELETE CASCADE,
    -- Written by the trigger below from the stage itself.
    tenant_id UUID NOT NULL
        CHECK (tenant_id <> '0193a5a0-0001-7000-8000-000000000001'),
    -- The access rules know Live by its name, so no other stage of a site has it.
    local_name VARCHAR(64) NOT NULL CHECK (local_name <> 'live'),
    is_default BOOLEAN NOT NULL DEFAULT FALSE,
    -- The network's stage this one was copied from by the upgrade.
    copied_from UUID,
    CONSTRAINT site_stage_local_name UNIQUE (tenant_id, local_name)
);
CREATE UNIQUE INDEX site_stage_default ON site_stage (tenant_id) WHERE is_default;
CREATE UNIQUE INDEX site_stage_copy ON site_stage (tenant_id, copied_from)
    WHERE copied_from IS NOT NULL;

COMMENT ON TABLE site_stage IS
    'The stages of every site but the main one: the name each has there, and the site''s default. A site with no default here creates on Live.';

CREATE FUNCTION site_stage_names_its_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    SELECT t.tenant_id INTO NEW.tenant_id FROM category_tag t WHERE t.id = NEW.tag_id;
    RETURN NEW;
END;
$$;
CREATE TRIGGER site_stage_names_its_site BEFORE INSERT OR UPDATE ON site_stage
    FOR EACH ROW EXECUTE FUNCTION site_stage_names_its_site();

-- The stage new content of `p_site` lands on when nothing names one: the one
-- answer every create and import reads.
CREATE FUNCTION default_stage_of(p_site UUID) RETURNS UUID LANGUAGE sql STABLE AS $$
    SELECT COALESCE(
        CASE WHEN p_site = '0193a5a0-0001-7000-8000-000000000001'
             THEN (SELECT tag_id FROM stage_config WHERE is_default)
             ELSE (SELECT tag_id FROM site_stage WHERE tenant_id = p_site AND is_default) END,
        '0193a5a0-0000-7000-8000-000000000001')
$$;

-- Whether a row of `p_site` may name `p_stage`: Live, a stage of that site, or
-- one that is gone (the history of an item outlives its stages).
CREATE FUNCTION stage_is_open_to(p_stage UUID, p_site UUID) RETURNS BOOLEAN
LANGUAGE sql STABLE AS $$
    SELECT NOT EXISTS (
        SELECT 1 FROM category_tag t
        WHERE t.id = p_stage AND t.tenant_id IS DISTINCT FROM p_site
          AND t.id <> '0193a5a0-0000-7000-8000-000000000001')
$$;

-- A stage stays on the site it was made on, and only the main site's stage is
-- the main site's default.
CREATE FUNCTION stage_keeps_its_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'a stage cannot move to another site'
        USING ERRCODE = 'check_violation', CONSTRAINT = 'stage_keeps_its_site', TABLE = 'category_tag';
END;
$$;
CREATE TRIGGER stage_keeps_its_site BEFORE UPDATE OF tenant_id ON category_tag
    FOR EACH ROW WHEN (OLD.tenant_id IS DISTINCT FROM NEW.tenant_id)
    EXECUTE FUNCTION stage_keeps_its_site();

CREATE FUNCTION stage_default_is_the_main_sites() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM category_tag t WHERE t.id = NEW.tag_id
               AND t.tenant_id <> '0193a5a0-0001-7000-8000-000000000001') THEN
        RAISE EXCEPTION 'the stage is another site''s: it cannot be the main site''s default'
            USING ERRCODE = 'check_violation', CONSTRAINT = 'stage_default_is_the_main_sites',
                  TABLE = 'stage_config';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER stage_default_is_the_main_sites BEFORE INSERT OR UPDATE OF is_default ON stage_config
    FOR EACH ROW WHEN (NEW.is_default)
    EXECUTE FUNCTION stage_default_is_the_main_sites();

-- ---------------------------------------------------------------------------
-- Which stage a row names
-- ---------------------------------------------------------------------------

-- The functions of the triggers here are those of the upgrade. The fourth file
-- gives each its lasting form, which refuses every stage but the site's own.

CREATE FUNCTION refuse_stage_of_another_site(p_table TEXT) RETURNS VOID LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'the stage is not a stage of this site'
        USING ERRCODE = 'check_violation', CONSTRAINT = 'stage_of_its_own_site', TABLE = p_table;
END;
$$;

-- The uuid an entity's id says, in whichever form it was written.
CREATE FUNCTION stage_entity_uuid(p_id TEXT) RETURNS UUID LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE WHEN digits ~ '^[0-9a-f]{32}$' THEN digits::uuid END
    FROM (SELECT right(regexp_replace(lower(p_id), '[^0-9a-f]', '', 'g'), 32) AS digits) d
$$;

-- The site of the item, alias or menu link `p_id`, NULL for one that is gone and
-- for what is no site's row.
CREATE FUNCTION stage_entity_site(p_type TEXT, p_id TEXT) RETURNS UUID LANGUAGE sql STABLE AS $$
    SELECT CASE p_type
        WHEN 'item' THEN (SELECT tenant_id FROM item WHERE id = stage_entity_uuid(p_id))
        WHEN 'menu_link' THEN (SELECT tenant_id FROM item WHERE id = stage_entity_uuid(p_id))
        WHEN 'tile' THEN (SELECT tenant_id FROM item WHERE id = stage_entity_uuid(p_id))
        WHEN 'url_alias' THEN (SELECT tenant_id FROM url_alias WHERE id = stage_entity_uuid(p_id))
    END
$$;

-- The site's copy of the network's stage `p_stage`, made when it has none. NULL when
-- that is no stage of the network, or one that only holds an undo.
CREATE FUNCTION site_stage_copy(p_site UUID, p_stage UUID) RETURNS UUID LANGUAGE plpgsql AS $$
DECLARE
    main CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    own UUID;
    shared RECORD;
BEGIN
    SELECT tag_id INTO own FROM site_stage WHERE tenant_id = p_site AND copied_from = p_stage;
    IF FOUND THEN
        RETURN own;
    END IF;
    SELECT t.*, c.machine_name, c.visibility, c.is_default INTO shared
    FROM category_tag t JOIN stage_config c ON c.tag_id = t.id
    WHERE t.id = p_stage AND t.tenant_id = main
      AND t.id <> '0193a5a0-0000-7000-8000-000000000001' AND c.machine_name NOT LIKE 'undo\_%';
    IF NOT FOUND OR p_site = main THEN
        RETURN NULL;
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('site_stage_copy ' || p_site || p_stage, 0));
    SELECT tag_id INTO own FROM site_stage WHERE tenant_id = p_site AND copied_from = p_stage;
    IF FOUND THEN
        RETURN own;
    END IF;
    own := gen_random_uuid();
    INSERT INTO category (tenant_id, id, label, description, hierarchy, weight, tag_type)
    SELECT p_site, id, label, description, hierarchy, weight, tag_type
    FROM category WHERE id = 'stages' AND tenant_id = main
    ON CONFLICT DO NOTHING;
    INSERT INTO category_tag (id, category_id, label, description, weight, created, changed, slug, tenant_id)
    VALUES (own, 'stages', shared.label, shared.description, shared.weight, shared.created,
            shared.changed, shared.slug, p_site);
    INSERT INTO stage_config (tag_id, machine_name, visibility, is_default)
    VALUES (own, 's_' || replace(own::text, '-', ''), shared.visibility, FALSE);
    INSERT INTO site_stage (tag_id, tenant_id, local_name, is_default, copied_from)
    VALUES (own, p_site, CASE shared.machine_name WHEN 'live' THEN 'live_stage' ELSE shared.machine_name END,
            shared.is_default
                AND NOT EXISTS (SELECT 1 FROM site_stage WHERE tenant_id = p_site AND is_default),
            p_stage);
    RETURN own;
END;
$$;

-- The copy a row of `p_site` that says `p_stage` goes to, or the refusal.
CREATE FUNCTION site_stage_for(p_site UUID, p_stage UUID, p_table TEXT) RETURNS UUID
LANGUAGE plpgsql AS $$
DECLARE
    own CONSTANT UUID := site_stage_copy(p_site, p_stage);
BEGIN
    IF own IS NULL THEN
        PERFORM refuse_stage_of_another_site(p_table);
    END IF;
    RETURN own;
END;
$$;

-- Whether the network's stage `p_stage` still has item `p_item`, or a pending change of
-- it: what the item holds there stays with it until it moves. Held until the
-- transaction ends, so that the item does not move in between.
CREATE FUNCTION stage_still_has(p_item UUID, p_stage UUID) RETURNS BOOLEAN
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM item WHERE id = p_item FOR KEY SHARE;
    RETURN EXISTS (SELECT 1 FROM item WHERE id = p_item AND stage_id = p_stage)
        OR EXISTS (SELECT 1 FROM stage_item_revision WHERE item_id = p_item AND stage_id = p_stage);
END;
$$;

CREATE FUNCTION item_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    own UUID;
BEGIN
    IF stage_is_open_to(NEW.stage_id, NEW.tenant_id) THEN
        RETURN NEW;
    END IF;
    own := site_stage_for(NEW.tenant_id, NEW.stage_id, TG_TABLE_NAME);
    -- A translation is beside its original, and a menu link beside those it may
    -- hang under: a site's links move all at once.
    IF NEW.kind = 8 THEN
        PERFORM 1 FROM item WHERE id = NEW.host_id FOR KEY SHARE;
        IF EXISTS (SELECT 1 FROM item WHERE id = NEW.host_id AND stage_id = NEW.stage_id) THEN
            RETURN NEW;
        END IF;
    ELSIF NEW.kind = 7 THEN
        IF EXISTS (SELECT 1 FROM item WHERE stage_id = NEW.stage_id AND tenant_id = NEW.tenant_id
                   AND kind = 7 AND id <> NEW.id) THEN
            RETURN NEW;
        END IF;
    END IF;
    NEW.stage_id := own;
    RETURN NEW;
END;
$$;

CREATE FUNCTION alias_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    own UUID;
    of_item UUID;
BEGIN
    IF stage_is_open_to(NEW.stage_id, NEW.tenant_id) THEN
        RETURN NEW;
    END IF;
    own := site_stage_for(NEW.tenant_id, NEW.stage_id, TG_TABLE_NAME);
    IF NEW.source LIKE '/item/%' THEN
        of_item := stage_entity_uuid(substring(NEW.source FROM 7 FOR 36));
        IF stage_still_has(of_item, NEW.stage_id) THEN
            RETURN NEW;
        END IF;
    END IF;
    NEW.stage_id := own;
    IF TG_OP = 'INSERT' THEN
        -- The release before finds no address of the item on its stage any more, and
        -- writes one: it takes the place of the one that has moved.
        DELETE FROM url_alias a
        WHERE a.tenant_id = NEW.tenant_id AND a.stage_id = own AND a.language = NEW.language
          AND ((a.alias = NEW.alias AND a.source = NEW.source)
               OR (NEW.revision_id IS NOT NULL AND a.revision_id IS NOT NULL
                   AND a.item_id = of_item));
    END IF;
    RETURN NEW;
END;
$$;

-- For the references and unique values an item holds.
CREATE FUNCTION stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF stage_is_open_to(NEW.stage_id, NEW.tenant_id)
       OR stage_still_has((to_jsonb(NEW) ->> CASE TG_TABLE_NAME WHEN 'item_reference' THEN 'source_id'
                                                               ELSE 'item_id' END)::uuid,
                          NEW.stage_id) THEN
        RETURN NEW;
    END IF;
    NEW.stage_id := site_stage_for(NEW.tenant_id, NEW.stage_id, TG_TABLE_NAME);
    RETURN NEW;
END;
$$;

-- A version made in a network stage keeps saying so until the stage points at it,
-- which the same save asks for next, by that stage. It is on a list, for the versions
-- have no index on their stage.
CREATE TABLE stage_version_late (id UUID PRIMARY KEY);

CREATE FUNCTION version_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT stage_is_open_to(NEW.stage_id, NEW.tenant_id) THEN
        PERFORM site_stage_for(NEW.tenant_id, NEW.stage_id, TG_TABLE_NAME);
        INSERT INTO stage_version_late VALUES (NEW.id) ON CONFLICT DO NOTHING;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION pending_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    site UUID;
    beside UUID;
    own UUID;
BEGIN
    SELECT tenant_id, stage_id INTO site, beside FROM item WHERE id = NEW.item_id FOR KEY SHARE;
    IF NOT FOUND OR stage_is_open_to(NEW.stage_id, site) THEN
        RETURN NEW;
    END IF;
    own := site_stage_for(site, NEW.stage_id, TG_TABLE_NAME);
    IF EXISTS (SELECT 1 FROM stage_item_revision p
               WHERE p.item_id = NEW.item_id AND p.stage_id = NEW.stage_id) THEN
        RETURN NEW;
    END IF;
    UPDATE item_revision SET stage_id = own, alias = item_alias_value(NEW.item_id, own)
    WHERE id = NEW.revision_id AND stage_id = NEW.stage_id;
    -- The save writes what the version refers to after this, whole.
    IF beside <> own THEN
        DELETE FROM item_reference WHERE source_id = NEW.item_id AND stage_id = own;
    END IF;
    NEW.stage_id := own;
    RETURN NEW;
END;
$$;

CREATE FUNCTION deletion_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    site CONSTANT UUID := stage_entity_site(NEW.entity_type, NEW.entity_id);
    own UUID;
BEGIN
    IF site IS NULL OR stage_is_open_to(NEW.stage_id, site) THEN
        RETURN NEW;
    END IF;
    own := site_stage_for(site, NEW.stage_id, TG_TABLE_NAME);
    IF NEW.entity_type = 'url_alias'
       AND stage_still_has((SELECT item_id FROM url_alias WHERE id = stage_entity_uuid(NEW.entity_id)),
                           NEW.stage_id) THEN
        RETURN NEW;
    END IF;
    NEW.stage_id := own;
    IF TG_OP = 'INSERT' THEN
        DELETE FROM stage_deletion
        WHERE stage_id = own AND entity_type = NEW.entity_type AND entity_id = NEW.entity_id;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION file_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT stage_is_open_to(NEW.media_stage_id, NEW.tenant_id) THEN
        NEW.media_stage_id := site_stage_for(NEW.tenant_id, NEW.media_stage_id, TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION config_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    site UUID;
BEGIN
    SELECT tenant_id INTO site FROM config_revision WHERE id = NEW.target_revision_id;
    IF FOUND AND NOT stage_is_open_to(NEW.stage_id, site) THEN
        NEW.stage_id := site_stage_for(site, NEW.stage_id, TG_TABLE_NAME);
        IF TG_OP = 'INSERT' THEN
            DELETE FROM config_stage_association
            WHERE stage_id = NEW.stage_id AND entity_type = NEW.entity_type
              AND entity_id = NEW.entity_id;
        END IF;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION retired_copy_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    site UUID;
BEGIN
    SELECT tenant_id INTO site FROM item WHERE id = NEW.original_id;
    IF FOUND AND NOT stage_is_open_to(NEW.stage_id, site) THEN
        NEW.stage_id := site_stage_for(site, NEW.stage_id, TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

-- A write on Live, which is nearly every one, runs none of them.
CREATE TRIGGER stage_of_its_own_site_insert BEFORE INSERT ON item
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001')
    EXECUTE FUNCTION item_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site_update BEFORE UPDATE OF stage_id, tenant_id ON item
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001'
                       AND (OLD.stage_id, OLD.tenant_id) IS DISTINCT FROM (NEW.stage_id, NEW.tenant_id))
    EXECUTE FUNCTION item_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site_insert BEFORE INSERT ON url_alias
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001')
    EXECUTE FUNCTION alias_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site_update BEFORE UPDATE OF stage_id, tenant_id ON url_alias
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001'
                       AND (OLD.stage_id, OLD.tenant_id) IS DISTINCT FROM (NEW.stage_id, NEW.tenant_id))
    EXECUTE FUNCTION alias_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site BEFORE INSERT ON item_revision
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001')
    EXECUTE FUNCTION version_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site BEFORE INSERT OR UPDATE ON item_reference
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001')
    EXECUTE FUNCTION stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site BEFORE INSERT OR UPDATE ON item_unique
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001')
    EXECUTE FUNCTION stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site BEFORE INSERT OR UPDATE OF media_stage_id, tenant_id ON file_managed
    FOR EACH ROW WHEN (NEW.media_stage_id <> '0193a5a0-0000-7000-8000-000000000001')
    EXECUTE FUNCTION file_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site BEFORE INSERT OR UPDATE ON stage_item_revision
    FOR EACH ROW EXECUTE FUNCTION pending_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site BEFORE INSERT OR UPDATE ON stage_deletion
    FOR EACH ROW EXECUTE FUNCTION deletion_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site BEFORE INSERT OR UPDATE ON config_stage_association
    FOR EACH ROW EXECUTE FUNCTION config_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site BEFORE INSERT OR UPDATE ON stage_retired_copy_translation
    FOR EACH ROW EXECUTE FUNCTION retired_copy_stage_of_its_own_site();

-- ---------------------------------------------------------------------------
-- Publish records name their site, which outlives their stage
-- ---------------------------------------------------------------------------

ALTER TABLE stage_publish ADD COLUMN tenant_id UUID;

CREATE FUNCTION stage_publish_names_its_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.tenant_id IS NULL THEN
        NEW.tenant_id := COALESCE((SELECT t.tenant_id FROM category_tag t WHERE t.id = NEW.stage_id),
                                  '0193a5a0-0001-7000-8000-000000000001');
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER stage_publish_names_its_site BEFORE INSERT ON stage_publish
    FOR EACH ROW EXECUTE FUNCTION stage_publish_names_its_site();

-- Its stage, and the one its undo is prepared in, are of that site, or gone. A
-- record from before this file says no site until the third one: it is the main
-- site's. Runs after the trigger above, which its name sorts behind.
CREATE FUNCTION stage_publish_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    site CONSTANT UUID := COALESCE(NEW.tenant_id, '0193a5a0-0001-7000-8000-000000000001');
BEGIN
    IF NOT stage_is_open_to(NEW.stage_id, site)
       OR NOT stage_is_open_to(NEW.undo_stage_id, site) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER stage_publish_stage_of_its_own_site
    BEFORE INSERT OR UPDATE OF stage_id, undo_stage_id, tenant_id ON stage_publish
    FOR EACH ROW EXECUTE FUNCTION stage_publish_stage_of_its_own_site();

-- The site of one entry of a publish record: what the record kept says it, else
-- the row the entry names. NULL when neither is there any more.
CREATE FUNCTION stage_publish_entry_site(p_key TEXT, p_before JSONB) RETURNS UUID
LANGUAGE sql STABLE AS $$
    SELECT COALESCE(
        stage_entity_uuid(p_before->'row'->>'tenant_id'),
        (SELECT tenant_id FROM item WHERE id = stage_entity_uuid(COALESCE(p_before->>'item', p_before->>'id', p_key))),
        (SELECT tenant_id FROM url_alias WHERE id = stage_entity_uuid(COALESCE(p_before->>'id', p_key))))
$$;

-- Every entity a publish record names, with its site: the main site's for one
-- that says none.
CREATE FUNCTION stage_publish_entities(p_undo JSONB, p_groups JSONB, p_items JSONB)
RETURNS TABLE (entity UUID, site UUID) LANGUAGE sql STABLE AS $$
    WITH named AS (
        SELECT stage_entity_uuid(u->>'key') AS entity,
               stage_publish_entry_site(u->>'key', NULLIF(u->'before', 'null')) AS site
        FROM jsonb_array_elements(p_undo) u
        UNION ALL
        -- What goes with a deleted item.
        SELECT stage_entity_uuid(r->>'id'), stage_entity_uuid(r->>'tenant_id')
        FROM jsonb_path_query(p_undo, '$[*].before.aliases[*]') r
        UNION ALL
        SELECT stage_entity_uuid(r->>'id'), stage_entity_uuid(r->>'tenant_id')
        FROM jsonb_path_query(p_undo, '$[*].before.menu_links[*]') r
        UNION ALL
        SELECT stage_entity_uuid(e->>'key'), stage_publish_entry_site(e->>'key', NULL)
        FROM jsonb_array_elements(p_groups) g, jsonb_array_elements(g->'entries') e
        UNION ALL
        SELECT stage_entity_uuid(i->>'item_id'), stage_publish_entry_site(i->>'item_id', NULL)
        FROM jsonb_array_elements(p_items) i
    )
    SELECT n.entity, COALESCE(max(n.site::text)::uuid, '0193a5a0-0001-7000-8000-000000000001')
    FROM named n WHERE n.entity IS NOT NULL GROUP BY n.entity
$$;

-- ---------------------------------------------------------------------------
-- The copies
-- ---------------------------------------------------------------------------

-- Each network stage and site with anything of the site in the stage. Also what a
-- publish of the site keeps to be undone: its rows name the stages their
-- versions were written in. And for every site the network's default, and each
-- stage the editorial workflow names: its moves were every site's.
CREATE TEMPORARY TABLE stage_wanted ON COMMIT DROP AS
WITH records AS MATERIALIZED (
    SELECT p.stage_id, p.undo, e.site
    FROM stage_publish p
    CROSS JOIN LATERAL (SELECT DISTINCT site FROM stage_publish_entities(p.undo, p.groups, p.items)) e
    WHERE e.site <> '0193a5a0-0001-7000-8000-000000000001'
), held AS (
    SELECT stage_id, tenant_id FROM item WHERE stage_id <> '0193a5a0-0000-7000-8000-000000000001'
    UNION SELECT stage_id, tenant_id FROM url_alias WHERE stage_id <> '0193a5a0-0000-7000-8000-000000000001'
    UNION SELECT stage_id, tenant_id FROM item_revision WHERE stage_id IS NOT NULL
    UNION SELECT stage_id, tenant_id FROM item_reference WHERE stage_id <> '0193a5a0-0000-7000-8000-000000000001'
    UNION SELECT stage_id, tenant_id FROM item_unique WHERE stage_id IS NOT NULL
    UNION SELECT media_stage_id, tenant_id FROM file_managed WHERE media_stage_id IS NOT NULL
    UNION SELECT p.stage_id, i.tenant_id FROM stage_item_revision p JOIN item i ON i.id = p.item_id
    UNION SELECT d.stage_id, stage_entity_site(d.entity_type, d.entity_id) FROM stage_deletion d
    UNION SELECT c.stage_id, r.tenant_id FROM config_stage_association c
          JOIN config_revision r ON r.id = c.target_revision_id
    UNION SELECT c.stage_id, i.tenant_id FROM stage_retired_copy_translation c
          JOIN item i ON i.id = c.original_id
    UNION SELECT stage_id, site FROM records
    UNION SELECT c.tag_id, r.site FROM records r JOIN stage_config c ON strpos(r.undo::text, c.tag_id::text) > 0
    UNION SELECT c.tag_id, t.id FROM stage_config c CROSS JOIN tenant t WHERE c.is_default
    UNION SELECT c.tag_id, t.id FROM stage_config c CROSS JOIN tenant t
          WHERE c.machine_name IN (
              SELECT x #>> '{}' FROM site_config w,
                     jsonb_path_query(w.value, '$.transitions[*].keyvalue() ? (@.key == "from" || @.key == "to").value') x
              WHERE w.key = 'workflow.editorial'
                AND w.tenant_id = '0193a5a0-0001-7000-8000-000000000001')
)
SELECT gen_random_uuid() AS id, h.stage_id, h.tenant_id
FROM held h
JOIN stage_config c ON c.tag_id = h.stage_id
JOIN tenant t ON t.id = h.tenant_id
WHERE h.stage_id <> '0193a5a0-0000-7000-8000-000000000001'
  AND h.tenant_id <> '0193a5a0-0001-7000-8000-000000000001';

INSERT INTO category (tenant_id, id, label, description, hierarchy, weight, tag_type)
SELECT DISTINCT w.tenant_id, c.id, c.label, c.description, c.hierarchy, c.weight, c.tag_type
FROM stage_wanted w
JOIN category c ON c.id = 'stages' AND c.tenant_id = '0193a5a0-0001-7000-8000-000000000001'
ON CONFLICT DO NOTHING;

INSERT INTO category_tag (id, category_id, label, description, weight, created, changed, slug, tenant_id)
SELECT w.id, 'stages', t.label, t.description, t.weight, t.created, t.changed, t.slug, w.tenant_id
FROM stage_wanted w JOIN category_tag t ON t.id = w.stage_id;

INSERT INTO stage_config (tag_id, machine_name, visibility, is_default)
SELECT w.id, 's_' || replace(w.id::text, '-', ''), c.visibility, FALSE
FROM stage_wanted w JOIN stage_config c ON c.tag_id = w.stage_id;

INSERT INTO site_stage (tag_id, tenant_id, local_name, is_default, copied_from)
SELECT w.id, w.tenant_id, CASE c.machine_name WHEN 'live' THEN 'live_stage' ELSE c.machine_name END,
       c.is_default, w.stage_id
FROM stage_wanted w JOIN stage_config c ON c.tag_id = w.stage_id;

-- ---------------------------------------------------------------------------
-- What moves to them
-- ---------------------------------------------------------------------------

-- A version is never changed but for its author, when an account goes, and for its
-- stage, when that becomes its site's copy. (The address it records goes with
-- that until the fourth file.)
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
       AND (to_jsonb(NEW) - 'stage_id' - 'alias') = (to_jsonb(OLD) - 'stage_id' - 'alias')
       AND EXISTS (SELECT 1 FROM site_stage s
                   WHERE s.tag_id = NEW.stage_id AND s.copied_from = OLD.stage_id
                     AND s.tenant_id = NEW.tenant_id)
    THEN
        RETURN NEW;
    END IF;

    RAISE EXCEPTION 'item_revision rows are immutable: the only permitted update is reattributing author_id when the author''s account is deleted';
END;
$$;

-- What an undo's generated stage holds, as `UNDO_STAGE_DIGEST`
-- (crates/kernel/src/stage/undo.rs) reads it.
CREATE FUNCTION stage_undo_digest(p_stage UUID) RETURNS TEXT LANGUAGE sql STABLE AS $$
    SELECT md5(COALESCE(string_agg(x, ',' ORDER BY x), '')) FROM (
        SELECT 'r:' || p.item_id || ':' || p.revision_id AS x FROM stage_item_revision p
        WHERE p.stage_id = p_stage
        UNION ALL SELECT 'd:' || d.entity_type || ':' || d.entity_id FROM stage_deletion d
        WHERE d.stage_id = p_stage
        UNION ALL SELECT 'i:' || i.id || ':' || COALESCE(i.current_revision_id::text, '')
        FROM item i WHERE i.stage_id = p_stage AND i.kind <> 7
        UNION ALL SELECT 'a:' || a.id || ':' || a.alias || ':' || a.source FROM url_alias a
        WHERE a.stage_id = p_stage
        UNION ALL
        SELECT 'm:' || i.id || ':' ||
               COALESCE(i.fields->>'_path', i.fields->'link'->>'uri',
                        '/item/' || (CASE WHEN i.fields->'link'->>'target_item' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                                          THEN (i.fields->'link'->>'target_item')::uuid END)::text, '')
               || ':' || i.title || ':' ||
               COALESCE((CASE WHEN COALESCE(i.fields->>'parent', i.fields->>'_under') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                              THEN COALESCE(i.fields->>'parent', i.fields->>'_under')::uuid END)::text, '')
        FROM item i WHERE i.stage_id = p_stage AND i.kind = 7
        UNION ALL SELECT 'c:' || c.entity_type || ':' || c.entity_id
        FROM config_stage_association c WHERE c.stage_id = p_stage) s
$$;

-- The prepared undos nobody changed since, which stay as ready as they are.
CREATE TABLE stage_undo_ready (publish_id UUID PRIMARY KEY);
INSERT INTO stage_undo_ready
SELECT id FROM stage_publish
WHERE undone_by IS NULL AND undo_stage_id IS NOT NULL
  AND undo_stage_digest = stage_undo_digest(undo_stage_id);

-- The address rows `p_ids`, to the copy. Of two at one address there, one the release
-- before wrote while the upgrade ran, the newer stays.
CREATE PROCEDURE stage_aliases_move(p_own UUID, p_ids UUID[]) LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM url_alias o USING url_alias s
    WHERE s.id = ANY (p_ids) AND o.stage_id = p_own AND o.tenant_id = s.tenant_id
      AND o.alias = s.alias AND o.language = s.language
      AND COALESCE(o.changed, o.created) < COALESCE(s.changed, s.created);
    DELETE FROM url_alias s USING url_alias o
    WHERE s.id = ANY (p_ids) AND s.stage_id <> p_own AND o.stage_id = p_own
      AND o.tenant_id = s.tenant_id AND o.alias = s.alias AND o.language = s.language;
    UPDATE url_alias SET stage_id = p_own WHERE id = ANY (p_ids);
END;
$$;

-- The deletion records of these kinds and ids on the network's stage, to the copy. Of two
-- of one thing the later stays.
CREATE PROCEDURE stage_deletions_move(p_shared UUID, p_own UUID, p_types TEXT[], p_ids TEXT[])
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM stage_deletion o USING unnest(p_types, p_ids) AS k(t, id), stage_deletion s
    WHERE s.stage_id = p_shared AND s.entity_type = k.t AND s.entity_id = k.id
      AND o.stage_id = p_own AND o.entity_type = k.t AND o.entity_id = k.id
      AND o.deleted_at < s.deleted_at;
    DELETE FROM stage_deletion s USING unnest(p_types, p_ids) AS k(t, id), stage_deletion o
    WHERE s.stage_id = p_shared AND s.entity_type = k.t AND s.entity_id = k.id
      AND o.stage_id = p_own AND o.entity_type = k.t AND o.entity_id = k.id;
    UPDATE stage_deletion s SET stage_id = p_own FROM unnest(p_types, p_ids) AS k(t, id)
    WHERE s.stage_id = p_shared AND s.entity_type = k.t AND s.entity_id = k.id;
END;
$$;

-- The items `p_ids`, whose rows the caller holds, with their translations and all they
-- hold on the network's stage, pending changes included, to the copy.
CREATE PROCEDURE stage_items_move(p_shared UUID, p_own UUID, p_ids UUID[])
LANGUAGE plpgsql AS $$
DECLARE
    ids UUID[];
    types TEXT[];
    gone TEXT[];
    aliases UUID[];
BEGIN
    SELECT p_ids || COALESCE(array_agg(id), '{}') INTO ids FROM (
        SELECT id FROM item WHERE kind = 8 AND host_id = ANY (p_ids) ORDER BY id FOR UPDATE) t;
    UPDATE item SET stage_id = p_own WHERE id = ANY (ids) AND stage_id = p_shared;

    DELETE FROM item_reference s USING item_reference o
    WHERE s.source_id = ANY (ids) AND s.stage_id = p_shared AND o.stage_id = p_own
      AND o.source_id = s.source_id AND o.target_id = s.target_id AND o.field = s.field;
    UPDATE item_reference SET stage_id = p_own WHERE source_id = ANY (ids) AND stage_id = p_shared;
    UPDATE item_unique SET stage_id = p_own WHERE item_id = ANY (ids) AND stage_id = p_shared;
    SELECT array_agg(d.entity_type), array_agg(d.entity_id) INTO types, gone
    FROM url_alias a JOIN stage_deletion d ON d.entity_type = 'url_alias' AND d.entity_id = a.id::text
    WHERE a.item_id = ANY (ids) AND d.stage_id = p_shared;
    IF gone IS NOT NULL THEN
        CALL stage_deletions_move(p_shared, p_own, types, gone);
    END IF;
    SELECT array_agg(id) INTO aliases FROM url_alias
    WHERE item_id = ANY (ids) AND stage_id = p_shared;
    IF aliases IS NOT NULL THEN
        CALL stage_aliases_move(p_own, aliases);
    END IF;

    -- Of two pending changes of one item, the one made last is pending. The other stays
    -- among the item's versions.
    DELETE FROM stage_item_revision p USING stage_item_revision q, item_revision rp, item_revision rq
    WHERE p.item_id = ANY (ids) AND q.item_id = p.item_id
      AND p.stage_id IN (p_shared, p_own) AND q.stage_id IN (p_shared, p_own)
      AND p.stage_id <> q.stage_id AND rp.id = p.revision_id AND rq.id = q.revision_id
      AND (rp.created, p.stage_id = p_own) < (rq.created, q.stage_id = p_own);
    UPDATE stage_item_revision SET stage_id = p_own WHERE item_id = ANY (ids) AND stage_id = p_shared;
    UPDATE item_revision SET stage_id = p_own WHERE item_id = ANY (ids) AND stage_id = p_shared;
END;
$$;

-- The deletion records and addresses site `p_site` still has on the network's stage, to
-- the copy.
CREATE PROCEDURE stage_leftovers_move(p_shared UUID, p_own UUID, p_site UUID)
LANGUAGE plpgsql AS $$
DECLARE
    types TEXT[];
    gone TEXT[];
    aliases UUID[];
BEGIN
    SELECT array_agg(entity_type ORDER BY entity_type, entity_id),
           array_agg(entity_id ORDER BY entity_type, entity_id) INTO types, gone
    FROM stage_deletion
    WHERE stage_id = p_shared AND stage_entity_site(entity_type, entity_id) = p_site;
    IF gone IS NOT NULL THEN
        CALL stage_deletions_move(p_shared, p_own, types, gone);
    END IF;
    SELECT array_agg(id) INTO aliases FROM url_alias
    WHERE stage_id = p_shared AND tenant_id = p_site;
    IF aliases IS NOT NULL THEN
        CALL stage_aliases_move(p_own, aliases);
    END IF;
END;
$$;

-- Moves `p_batch` items at a time with what each holds, each batch in a transaction of
-- its own. Run again, it goes on where it stopped, also in a database that has a row on
-- the network's stage and on the copy both. A site's menu links move all at once: a
-- link is on the stage of the one it hangs under.
--
-- It gives way to a save: it passes over an item somebody holds and comes back to it,
-- and gives up a batch that has to wait, before the database would choose between the
-- two of them.
CREATE PROCEDURE stages_to_their_sites(p_batch INT) LANGUAGE plpgsql AS $$
DECLARE
    c RECORD;
    ids UUID[];
    step TEXT;
    moved BIGINT;
    again INT := 0;
BEGIN
    PERFORM set_config('lock_timeout', '500ms', false);
    FOR c IN SELECT tag_id AS own, copied_from AS shared, tenant_id AS site FROM site_stage
             WHERE copied_from IS NOT NULL ORDER BY tenant_id, copied_from LOOP
        FOREACH step IN ARRAY ARRAY['items', 'links', 'changes', 'rest'] LOOP
            LOOP
                BEGIN
                    ids := NULL;
                    moved := 0;
                    IF step = 'items' THEN
                        SELECT array_agg(id) INTO ids FROM (
                            SELECT id FROM item
                            WHERE stage_id = c.shared AND tenant_id = c.site AND kind NOT IN (7, 8)
                            LIMIT p_batch FOR UPDATE SKIP LOCKED) i;
                        IF ids IS NULL THEN
                            SELECT count(*) INTO moved FROM (
                                SELECT 1 FROM item
                                WHERE stage_id = c.shared AND tenant_id = c.site
                                  AND kind NOT IN (7, 8) LIMIT 1) i;
                        END IF;
                    ELSIF step = 'links' THEN
                        IF EXISTS (SELECT 1 FROM item WHERE stage_id = c.shared
                                   AND tenant_id = c.site AND kind = 7) THEN
                            PERFORM 1 FROM menu WHERE tenant_id = c.site ORDER BY name FOR UPDATE;
                            SELECT array_agg(id) INTO ids FROM (
                                SELECT id FROM item
                                WHERE stage_id = c.shared AND tenant_id = c.site AND kind = 7
                                ORDER BY id FOR UPDATE) i;
                        END IF;
                    ELSIF step = 'changes' THEN
                        SELECT array_agg(id) INTO ids FROM (
                            SELECT i.id FROM stage_item_revision p JOIN item i ON i.id = p.item_id
                            WHERE p.stage_id = c.shared AND i.tenant_id = c.site
                            LIMIT p_batch FOR UPDATE OF i SKIP LOCKED) i;
                        IF ids IS NULL THEN
                            SELECT count(*) INTO moved FROM (
                                SELECT 1 FROM stage_item_revision p JOIN item i ON i.id = p.item_id
                                WHERE p.stage_id = c.shared AND i.tenant_id = c.site LIMIT 1) i;
                        END IF;
                    ELSE
                        -- A translation whose original has moved, and the addresses of no item.
                        SELECT array_agg(id) INTO ids FROM (
                            SELECT id FROM item WHERE stage_id = c.shared AND tenant_id = c.site
                            LIMIT p_batch FOR UPDATE) i;
                        CALL stage_leftovers_move(c.shared, c.own, c.site);
                        DELETE FROM config_stage_association a USING config_revision r,
                               config_stage_association o
                        WHERE a.stage_id = c.shared AND r.id = a.target_revision_id
                          AND r.tenant_id = c.site AND o.stage_id = c.own
                          AND o.entity_type = a.entity_type AND o.entity_id = a.entity_id;
                        UPDATE config_stage_association a SET stage_id = c.own
                        FROM config_revision r
                        WHERE a.stage_id = c.shared AND r.id = a.target_revision_id
                          AND r.tenant_id = c.site;
                        UPDATE stage_retired_copy_translation t SET stage_id = c.own
                        FROM item i WHERE t.stage_id = c.shared AND i.id = t.original_id
                          AND i.tenant_id = c.site;
                    END IF;
                    IF ids IS NOT NULL THEN
                        CALL stage_items_move(c.shared, c.own, ids);
                        moved := 1;
                    ELSIF moved > 0 THEN
                        -- Somebody holds what is left.
                        PERFORM pg_sleep(0.05);
                    END IF;
                    again := 0;
                EXCEPTION
                    WHEN lock_not_available OR deadlock_detected THEN
                        moved := 1;
                        PERFORM pg_sleep(0.05);
                    WHEN unique_violation THEN
                        -- A save in the same moment wrote what this one moves.
                        again := again + 1;
                        IF again > 50 THEN
                            RAISE;
                        END IF;
                        moved := 1;
                        PERFORM pg_sleep(0.05);
                END;
                COMMIT;
                EXIT WHEN moved = 0;
            END LOOP;
        END LOOP;
    END LOOP;

    -- What the items on Live hold for a network stage without a pending change, one
    -- statement for each table.
    FOREACH step IN ARRAY ARRAY['references', 'values', 'files'] LOOP
        LOOP
            BEGIN
                IF step = 'references' THEN
                    DELETE FROM item_reference r USING site_stage s, item_reference o
                    WHERE s.copied_from = r.stage_id AND s.tenant_id = r.tenant_id
                      AND o.stage_id = s.tag_id AND o.source_id = r.source_id
                      AND o.target_id = r.target_id AND o.field = r.field;
                    UPDATE item_reference r SET stage_id = s.tag_id FROM site_stage s
                    WHERE s.copied_from = r.stage_id AND s.tenant_id = r.tenant_id;
                ELSIF step = 'values' THEN
                    UPDATE item_unique u SET stage_id = s.tag_id FROM site_stage s
                    WHERE s.copied_from = u.stage_id AND s.tenant_id = u.tenant_id;
                ELSE
                    UPDATE file_managed f SET media_stage_id = s.tag_id FROM site_stage s
                    WHERE s.copied_from = f.media_stage_id AND s.tenant_id = f.tenant_id;
                END IF;
                moved := 0;
            EXCEPTION WHEN lock_not_available OR deadlock_detected THEN
                moved := 1;
                PERFORM pg_sleep(0.05);
            END;
            COMMIT;
            EXIT WHEN moved = 0;
        END LOOP;
    END LOOP;
    PERFORM set_config('lock_timeout', '0', false);

    -- The versions a stage published long ago have no index on their stage: they are
    -- listed once. Nobody else changes a version.
    DROP TABLE IF EXISTS stage_versions;
    CREATE TEMPORARY TABLE stage_versions AS
        SELECT r.id, s.tag_id AS own, row_number() OVER () AS n FROM item_revision r
        JOIN site_stage s ON s.copied_from = r.stage_id AND s.tenant_id = r.tenant_id;
    COMMIT;
    CREATE INDEX ON stage_versions (n);
    moved := 0;
    WHILE moved < COALESCE((SELECT max(n) FROM stage_versions), 0) LOOP
        UPDATE item_revision r SET stage_id = v.own FROM stage_versions v
        WHERE v.n > moved AND v.n <= moved + p_batch AND r.id = v.id;
        moved := moved + p_batch;
        COMMIT;
    END LOOP;
    DROP TABLE stage_versions;
END;
$$;

-- ---------------------------------------------------------------------------
-- A site that goes takes its stages and what is in them
-- ---------------------------------------------------------------------------

-- What is on Live still keeps the site (`tenant_with_items_stays`).
CREATE FUNCTION tenant_stages_deleted() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    own UUID[];
BEGIN
    DELETE FROM stage_publish WHERE tenant_id = OLD.id;
    SELECT array_agg(id) INTO own FROM category_tag WHERE tenant_id = OLD.id AND id <> live;
    IF own IS NULL THEN
        RETURN OLD;
    END IF;
    DELETE FROM config_stage_association WHERE stage_id = ANY (own);
    DELETE FROM stage_deletion WHERE stage_id = ANY (own);
    DELETE FROM stage_retired_copy_translation WHERE stage_id = ANY (own);
    DELETE FROM item_revision WHERE id IN
        (SELECT revision_id FROM stage_item_revision WHERE stage_id = ANY (own));
    DELETE FROM stage_item_revision WHERE stage_id = ANY (own);
    DELETE FROM url_alias WHERE stage_id = ANY (own);
    DELETE FROM item WHERE stage_id = ANY (own);
    DELETE FROM category_tag WHERE id = ANY (own);
    RETURN OLD;
END;
$$;
CREATE TRIGGER tenant_stages_deleted BEFORE DELETE ON tenant
    FOR EACH ROW EXECUTE FUNCTION tenant_stages_deleted();

-- ---------------------------------------------------------------------------
-- Who works in them
-- ---------------------------------------------------------------------------

-- A site's owner, and nobody else there until the owner says so. What another
-- role of a site was given before meant nothing, since no role of a site could
-- hold these, and must not start to.
DELETE FROM role_permissions p USING roles r
WHERE r.id = p.role_id AND r.tenant_id IS NOT NULL
  AND r.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
  AND r.machine_name <> 'owner'
  AND p.permission IN ('administer site stages', 'use stages', 'publish stages');
INSERT INTO role_permissions (role_id, permission)
SELECT r.id, p.permission
FROM roles r
CROSS JOIN (VALUES ('administer site stages'), ('use stages'), ('publish stages')) AS p (permission)
WHERE r.tenant_id IS NOT NULL
  AND r.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
  AND r.machine_name = 'owner'
ON CONFLICT DO NOTHING;

-- None of them comes to another role of a new site from the network's roles.
CREATE OR REPLACE FUNCTION site_implicit_role_may_hold(permission text)
 RETURNS boolean
 LANGUAGE sql
 IMMUTABLE
AS $$
    SELECT permission <> ALL (ARRAY[
        'administer site',
        'administer site configuration',
        'access site reports',
        'bypass maintenance mode',
        'administer content',
        'administer content types',
        'administer group types',
        'administer gathers',
        'administer menus',
        'administer text formats',
        'administer themes',
        'administer templates',
        'administer plugins',
        'administer access rules',
        'administer users',
        'access user profiles',
        'administer languages',
        'administer locale',
        'administer image styles',
        'administer oauth clients',
        'administer external login',
        'administer webhooks',
        'administer captcha',
        'administer seo',
        'administer site stages',
        'use stages',
        'publish stages',
        'apply proposals',
        'clear caches',
        'run cron',
        'view timers',
        'administer timers',
        'configure ai',
        'view ai usage',
        'view audit log',
        'view pii'
    ])
    AND (
        permission NOT LIKE 'use %'
        OR permission LIKE 'use editorial transition %'
        OR permission = ANY (ARRAY[
            'use filtered_html',
            'use ai chat',
            'use ai assistant',
            'use ai embeddings',
            'use ai image generation',
            'use block editor',
            'use page builder'
        ])
    )
$$
;
