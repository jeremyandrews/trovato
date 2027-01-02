-- BG57s9: every site has its own stages, 1 of 3.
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
--   1. This file: the tables, the rule that a row names Live or a stage of its
--      own site, and the copies. From here on no site's row can enter another
--      site's stage.
--   2. What each site has in a network stage moves to its copy, in batches.
--   3. The publish records: a record of several sites becomes one for each.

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
-- A row names Live or a stage of its own site
-- ---------------------------------------------------------------------------

CREATE FUNCTION refuse_stage_of_another_site(p_table TEXT) RETURNS VOID LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'the stage is not a stage of this site'
        USING ERRCODE = 'check_violation', CONSTRAINT = 'stage_of_its_own_site', TABLE = p_table;
END;
$$;

-- For a table whose rows name their site and their stage.
CREATE FUNCTION stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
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
CREATE FUNCTION item_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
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

CREATE FUNCTION file_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT stage_is_open_to(NEW.media_stage_id, NEW.tenant_id) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION pending_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM item i WHERE i.id = NEW.item_id
               AND NOT stage_is_open_to(NEW.stage_id, i.tenant_id)) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION config_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM config_revision r WHERE r.id = NEW.target_revision_id
               AND NOT stage_is_open_to(NEW.stage_id, r.tenant_id)) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION retired_copy_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM item i WHERE i.id = NEW.original_id
               AND NOT stage_is_open_to(NEW.stage_id, i.tenant_id)) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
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

CREATE FUNCTION deletion_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    site UUID := stage_entity_site(NEW.entity_type, NEW.entity_id);
BEGIN
    IF site IS NOT NULL AND NOT stage_is_open_to(NEW.stage_id, site) THEN
        PERFORM refuse_stage_of_another_site(TG_TABLE_NAME);
    END IF;
    RETURN NEW;
END;
$$;

-- A write on Live, which is nearly every one, runs none of them. The lock each
-- takes is held to the end of this file, so no row comes in between the rule and
-- the list of copies below.
CREATE TRIGGER stage_of_its_own_site_insert BEFORE INSERT ON item
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001')
    EXECUTE FUNCTION item_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site_update BEFORE UPDATE OF stage_id, tenant_id ON item
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001'
                       AND (OLD.stage_id, OLD.tenant_id) IS DISTINCT FROM (NEW.stage_id, NEW.tenant_id))
    EXECUTE FUNCTION item_stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site_insert BEFORE INSERT ON url_alias
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001')
    EXECUTE FUNCTION stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site_update BEFORE UPDATE OF stage_id, tenant_id ON url_alias
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001'
                       AND (OLD.stage_id, OLD.tenant_id) IS DISTINCT FROM (NEW.stage_id, NEW.tenant_id))
    EXECUTE FUNCTION stage_of_its_own_site();
CREATE TRIGGER stage_of_its_own_site BEFORE INSERT ON item_revision
    FOR EACH ROW WHEN (NEW.stage_id <> '0193a5a0-0000-7000-8000-000000000001')
    EXECUTE FUNCTION stage_of_its_own_site();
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
-- versions were written in.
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

-- Moves `p_batch` rows at a time, each batch in a transaction of its own. Run
-- again, it goes on where it stopped. An item moves with its translations, and a
-- site's menu links all at once: neither may be on another stage than what they
-- hang on.
CREATE PROCEDURE stages_to_their_sites(p_batch INT) LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    c RECORD;
    ids UUID[];
    moved BIGINT;
BEGIN
    FOR c IN SELECT tag_id AS own, copied_from AS shared, tenant_id AS site FROM site_stage
             WHERE copied_from IS NOT NULL ORDER BY tenant_id, copied_from LOOP
        LOOP
            SELECT array_agg(id) INTO ids FROM (
                SELECT id FROM item
                WHERE stage_id = c.shared AND tenant_id = c.site AND kind NOT IN (7, 8)
                LIMIT p_batch FOR UPDATE) i;
            EXIT WHEN ids IS NULL;
            UPDATE item SET stage_id = c.own
            WHERE stage_id = c.shared AND (id = ANY (ids) OR (kind = 8 AND host_id = ANY (ids)));
            COMMIT;
        END LOOP;
        UPDATE item SET stage_id = c.own WHERE stage_id = c.shared AND tenant_id = c.site;
        COMMIT;
        LOOP
            UPDATE url_alias SET stage_id = c.own WHERE id IN (
                SELECT id FROM url_alias WHERE stage_id = c.shared AND tenant_id = c.site LIMIT p_batch);
            GET DIAGNOSTICS moved = ROW_COUNT;
            COMMIT;
            EXIT WHEN moved = 0;
        END LOOP;
        UPDATE stage_deletion SET stage_id = c.own
        WHERE stage_id = c.shared AND stage_entity_site(entity_type, entity_id) = c.site;
        UPDATE config_stage_association a SET stage_id = c.own
        FROM config_revision r
        WHERE a.stage_id = c.shared AND r.id = a.target_revision_id AND r.tenant_id = c.site;
        UPDATE stage_retired_copy_translation t SET stage_id = c.own
        FROM item i WHERE t.stage_id = c.shared AND i.id = t.original_id AND i.tenant_id = c.site;
        COMMIT;
        LOOP
            UPDATE stage_item_revision p SET stage_id = c.own WHERE p.stage_id = c.shared AND p.item_id IN (
                SELECT q.item_id FROM stage_item_revision q JOIN item i ON i.id = q.item_id
                WHERE q.stage_id = c.shared AND i.tenant_id = c.site LIMIT p_batch);
            GET DIAGNOSTICS moved = ROW_COUNT;
            COMMIT;
            EXIT WHEN moved = 0;
        END LOOP;
    END LOOP;

    UPDATE item_reference r SET stage_id = s.tag_id FROM site_stage s
        WHERE s.copied_from = r.stage_id AND s.tenant_id = r.tenant_id;
    COMMIT;
    UPDATE item_unique u SET stage_id = s.tag_id FROM site_stage s
        WHERE s.copied_from = u.stage_id AND s.tenant_id = u.tenant_id;
    COMMIT;
    UPDATE file_managed f SET media_stage_id = s.tag_id FROM site_stage s
        WHERE s.copied_from = f.media_stage_id AND s.tenant_id = f.tenant_id;
    COMMIT;
    -- The versions, also those a stage published long ago, have no index on their
    -- stage: they are listed once.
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
