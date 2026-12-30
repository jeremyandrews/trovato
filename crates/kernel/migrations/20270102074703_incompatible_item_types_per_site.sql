-- Every site has its own item types (hosted tenancy part S5,
-- docs/design/hosted-tenancy.md, "What S5 built").
--
-- `item_type` holds what the code ships (the catalogue) and the main site's
-- templates, which `template` marks; `site_item_type` holds every site's own,
-- the main site's copies of catalogue types included. A site reads its own,
-- else the catalogue, and the main site its templates too. That rule is
-- written once here, in `item_type_of` (one name) and `item_types_of` (all
-- of them), and once in `crates/kernel/src/models/item_type.rs`; no other
-- statement reads the two tables to look a type up.
--
-- What this file does:
--
--   1. The mark, the kind of a site's own type, and the table that says a kind
--      of definition was divided between catalogue, templates and sites.
--   2. The two functions, and the end of the rule that a site's own type may
--      not have a catalogue type's name.
--   3. Every function and trigger that looked a type up by its name alone
--      looks it up on the item's own site.
--   4. Stops, naming the types and the sites, when an item has a type its site
--      does not have.
--
-- It copies no type: which rows are the catalogue's only the kernel knows, by
-- the definitions it ships, so the first start divides them, before it answers
-- a request (`crates/kernel/src/services/catalogue_split.rs`).
--
-- The previous release reads the main site's types from `item_type` alone, and
-- would show a site a type the site had put back: it must not run beside this
-- one, and the upgrade needs planned downtime (UPGRADING.md).

-- ---------------------------------------------------------------------------
-- 1. The tables
-- ---------------------------------------------------------------------------

-- False for a row a plugin's migration inserts, which names no such column.
ALTER TABLE item_type ADD COLUMN template BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE site_item_type ADD COLUMN kind TEXT NOT NULL DEFAULT 'content'
    REFERENCES item_kind (name);

-- One row for each kind of definition the first start divided (`item_type`).
CREATE TABLE catalogue_split (
    kind VARCHAR(32) PRIMARY KEY CHECK (kind ~ '^[a-z][a-z_]*$'),
    -- Unix seconds: when it was done.
    finished BIGINT NOT NULL
);

-- An install nobody has set up yet holds only what the code ships.
INSERT INTO catalogue_split (kind, finished)
SELECT 'item_type', EXTRACT(EPOCH FROM NOW())::BIGINT
WHERE NOT EXISTS (SELECT 1 FROM site_config WHERE key = 'installed' AND value = 'true'::jsonb)
  AND NOT EXISTS (SELECT 1 FROM tenant WHERE id <> '0193a5a0-0001-7000-8000-000000000001')
  AND NOT EXISTS (SELECT 1 FROM users WHERE service_kind IS NULL
                  AND id <> '00000000-0000-0000-0000-000000000000');

-- ---------------------------------------------------------------------------
-- 2. A site's own, else the catalogue's, and the main site its templates
-- ---------------------------------------------------------------------------

DROP TRIGGER item_type_no_shadow ON item_type;
DROP TRIGGER site_item_type_no_shadow ON site_item_type;
DROP FUNCTION site_item_type_no_shadow();

-- The type `p_type` as the site `p_tenant` reads it (the main site when null):
-- one row, or none when the site has no such type. Written so that the planner
-- puts it into the statement that calls it: join it as
--     JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE
CREATE FUNCTION item_type_of(p_tenant UUID, p_type TEXT)
RETURNS TABLE (own BOOLEAN, type TEXT, label TEXT, description TEXT, has_title BOOLEAN,
               title_label TEXT, plugin TEXT, settings JSONB, kind TEXT)
LANGUAGE sql STABLE AS $$
    SELECT TRUE, s.type::text, s.label::text, s.description, s.has_title, s.title_label::text,
           s.plugin::text, COALESCE(s.settings, '{}'::jsonb), s.kind
    FROM site_item_type s
    WHERE s.tenant_id = COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
      AND s.type = p_type
    UNION ALL
    SELECT FALSE, c.type::text, c.label::text, c.description, c.has_title, c.title_label::text,
           c.plugin::text, COALESCE(c.settings, '{}'::jsonb), c.kind
    FROM item_type c
    WHERE c.type = p_type
      AND (NOT c.template OR COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
                             = '0193a5a0-0001-7000-8000-000000000001'::uuid)
      AND NOT EXISTS (
          SELECT 1 FROM site_item_type o
          WHERE o.tenant_id = COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
            AND o.type = c.type)
$$;

-- Every type the site `p_tenant` reads (the main site when null), each name
-- once.
CREATE FUNCTION item_types_of(p_tenant UUID)
RETURNS TABLE (own BOOLEAN, type TEXT, label TEXT, description TEXT, has_title BOOLEAN,
               title_label TEXT, plugin TEXT, settings JSONB, kind TEXT)
LANGUAGE sql STABLE AS $$
    SELECT TRUE, s.type::text, s.label::text, s.description, s.has_title, s.title_label::text,
           s.plugin::text, COALESCE(s.settings, '{}'::jsonb), s.kind
    FROM site_item_type s
    WHERE s.tenant_id = COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
    UNION ALL
    SELECT FALSE, c.type::text, c.label::text, c.description, c.has_title, c.title_label::text,
           c.plugin::text, COALESCE(c.settings, '{}'::jsonb), c.kind
    FROM item_type c
    WHERE (NOT c.template OR COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
                             = '0193a5a0-0001-7000-8000-000000000001'::uuid)
      AND NOT EXISTS (
          SELECT 1 FROM site_item_type o
          WHERE o.tenant_id = COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
            AND o.type = c.type)
$$;

-- ---------------------------------------------------------------------------
-- 3a. An item has a type of its own site, and that type's kind
-- ---------------------------------------------------------------------------

CREATE OR REPLACE FUNCTION item_type_known() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    -- FOR KEY SHARE, as a foreign key would take it: a concurrent delete of the
    -- type waits for this transaction, and its own check then sees this item.
    PERFORM 1 FROM site_item_type
        WHERE tenant_id = NEW.tenant_id AND type = NEW.type FOR KEY SHARE;
    IF NOT FOUND THEN
        PERFORM 1 FROM item_type
            WHERE type = NEW.type
              AND (NOT template OR NEW.tenant_id = '0193a5a0-0001-7000-8000-000000000001')
            FOR KEY SHARE;
    END IF;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'item type % is not a type of this site', NEW.type
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION item_set_kind() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    type_kind SMALLINT;
BEGIN
    -- The kind of a site's own type never changes, so its row needs no lock.
    SELECT item_kind_code(kind) INTO type_kind FROM site_item_type
        WHERE tenant_id = NEW.tenant_id AND type = NEW.type;
    IF NOT FOUND THEN
        -- FOR SHARE, not the FOR KEY SHARE of the type check: a change of the
        -- type's kind (an update of a non-key column) waits for this insert to
        -- commit, where its `EXISTS` then sees the item, and an insert that
        -- finds the kind mid-change waits for it and reads the committed one.
        SELECT item_kind_code(kind) INTO type_kind FROM item_type
            WHERE type = NEW.type
              AND (NOT template OR NEW.tenant_id = '0193a5a0-0001-7000-8000-000000000001')
            FOR SHARE;
    END IF;
    NEW.kind := COALESCE(type_kind, 0);
    IF TG_OP = 'UPDATE' AND NEW.kind IS DISTINCT FROM OLD.kind THEN
        RAISE EXCEPTION 'cannot change the type of item % from % to %: their kinds differ (% and %)',
            OLD.id, OLD.type, NEW.type, OLD.kind, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_set_kind';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER item_set_kind ON item;
CREATE TRIGGER item_set_kind BEFORE INSERT OR UPDATE OF type, kind, tenant_id ON item
    FOR EACH ROW EXECUTE FUNCTION item_set_kind();

-- The kind of a catalogue type or template changes only while nothing is of it:
-- no item of a site that reads the row, and no site's copy of a catalogue type,
-- which is of the kind it was copied with.
CREATE OR REPLACE FUNCTION item_type_keep_kind() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind IS NOT DISTINCT FROM OLD.kind THEN
        RETURN NEW;
    END IF;
    IF EXISTS (SELECT 1 FROM item i WHERE i.type = OLD.type
               AND NOT EXISTS (SELECT 1 FROM site_item_type s
                               WHERE s.tenant_id = i.tenant_id AND s.type = i.type)) THEN
        RAISE EXCEPTION 'cannot change the kind of item type % from % to %: it has items',
            OLD.type, OLD.kind, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_type_keep_kind';
    END IF;
    IF NOT NEW.template AND EXISTS (SELECT 1 FROM site_item_type WHERE type = OLD.type) THEN
        RAISE EXCEPTION 'cannot change the kind of item type % from % to %: a site has its own copy',
            OLD.type, OLD.kind, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_type_keep_kind';
    END IF;
    RETURN NEW;
END;
$$;

-- A site's own type is of the kind of the catalogue type of its name, and of
-- that kind for good; one no catalogue type covers is content, unless it is the
-- copy of a template of another kind.
CREATE FUNCTION site_item_type_keep_kind() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    base RECORD;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF NEW.kind IS DISTINCT FROM OLD.kind THEN
            RAISE EXCEPTION 'cannot change the kind of item type % from % to %: a site''s own type keeps its kind',
                OLD.type, OLD.kind, NEW.kind
                USING ERRCODE = 'check_violation', CONSTRAINT = 'item_type_keep_kind';
        END IF;
        RETURN NEW;
    END IF;
    -- The insert half of an upsert whose row is there: the update half checks.
    IF EXISTS (SELECT 1 FROM site_item_type WHERE tenant_id = NEW.tenant_id AND type = NEW.type) THEN
        RETURN NEW;
    END IF;
    SELECT t.kind, t.template INTO base FROM item_type t WHERE t.type = NEW.type FOR SHARE;
    IF FOUND AND NEW.kind = base.kind THEN
        RETURN NEW;
    END IF;
    IF (FOUND AND NOT base.template) OR NEW.kind <> 'content' THEN
        RAISE EXCEPTION 'item type % of a site is of kind %, not %', NEW.type,
            CASE WHEN base.template IS FALSE THEN base.kind ELSE 'content' END, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_type_keep_kind';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER site_item_type_keep_kind BEFORE INSERT OR UPDATE OF kind ON site_item_type
    FOR EACH ROW EXECUTE FUNCTION site_item_type_keep_kind();

-- ---------------------------------------------------------------------------
-- 3b. A type leaves a site only when its items keep one
-- ---------------------------------------------------------------------------

-- A site's own type goes when it has no items, or when a type of the same name
-- the site reads without it takes them: that is how a changed type is put back
-- as shipped. A catalogue type or template goes, or becomes a template, when no
-- site that reads it has items of it.
CREATE OR REPLACE FUNCTION item_type_unused() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_TABLE_NAME = 'site_item_type' THEN
        IF TG_OP = 'UPDATE' AND NEW.type IS NOT DISTINCT FROM OLD.type THEN
            RETURN NULL;
        END IF;
        PERFORM 1 FROM item_type t
            WHERE t.type = OLD.type AND t.kind = OLD.kind
              AND (NOT t.template OR OLD.tenant_id = '0193a5a0-0001-7000-8000-000000000001')
            FOR SHARE;
        IF FOUND THEN
            RETURN NULL;
        END IF;
        -- A site deleted with its types takes its items in the same statement.
        IF EXISTS (SELECT 1 FROM tenant WHERE id = OLD.tenant_id)
           AND EXISTS (SELECT 1 FROM item WHERE type = OLD.type AND tenant_id = OLD.tenant_id) THEN
            RAISE EXCEPTION 'items of type % still exist', OLD.type
                USING ERRCODE = 'foreign_key_violation';
        END IF;
        RETURN NULL;
    END IF;
    IF TG_OP = 'UPDATE' AND NEW.type IS NOT DISTINCT FROM OLD.type
       AND (OLD.template OR NOT NEW.template) THEN
        RETURN NULL;
    END IF;
    IF EXISTS (
        SELECT 1 FROM item i
        WHERE i.type = OLD.type
          AND (NOT OLD.template OR i.tenant_id = '0193a5a0-0001-7000-8000-000000000001')
          -- One that becomes a template is still the main site's.
          AND (TG_OP = 'DELETE' OR NEW.type IS DISTINCT FROM OLD.type
               OR i.tenant_id <> '0193a5a0-0001-7000-8000-000000000001')
          AND NOT EXISTS (SELECT 1 FROM site_item_type s
                          WHERE s.tenant_id = i.tenant_id AND s.type = i.type)
    ) THEN
        RAISE EXCEPTION 'items of type % still exist', OLD.type
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER item_type_unused ON item_type;
CREATE TRIGGER item_type_unused AFTER DELETE OR UPDATE OF type, template ON item_type
    FOR EACH ROW EXECUTE FUNCTION item_type_unused();

-- ---------------------------------------------------------------------------
-- 3c. Unique fields
-- ---------------------------------------------------------------------------

-- What a site reads as the type before the change is compared with what it
-- reads after: a site's first change of a catalogue type starts from the
-- catalogue's rules, putting it back ends with them, and a change of the
-- catalogue's row or a template concerns only the sites that read it.
CREATE OR REPLACE FUNCTION item_unique_definition_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    main CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    of_site CONSTANT BOOLEAN := TG_TABLE_NAME = 'site_item_type';
    site UUID;
    main_only BOOLEAN := FALSE;
    name TEXT;
    old_rules JSONB := '{}'::jsonb;
    new_rules JSONB := '{}'::jsonb;
    stored JSONB;
    upserting BOOLEAN := FALSE;
    field TEXT;
    locked BOOLEAN := FALSE;
BEGIN
    IF of_site THEN
        IF TG_OP = 'DELETE' THEN
            site := OLD.tenant_id;
            name := OLD.type;
            old_rules := item_unique_rules(OLD.settings);
            SELECT item_unique_rules(t.settings) INTO new_rules FROM item_type t
                WHERE t.type = name AND (NOT t.template OR site = main);
            -- Nothing covers the type, so it goes only with no items left; or the
            -- whole site goes, and its items with it.
            IF NOT FOUND OR NOT EXISTS (SELECT 1 FROM tenant WHERE id = site) THEN
                RETURN OLD;
            END IF;
        ELSE
            site := NEW.tenant_id;
            name := NEW.type;
            new_rules := item_unique_rules(NEW.settings);
            IF TG_OP = 'UPDATE' AND OLD.type = NEW.type THEN
                old_rules := item_unique_rules(OLD.settings);
            ELSE
                -- An upsert (`INSERT ... ON CONFLICT DO UPDATE`) fires this for
                -- the insert first, with no OLD: the stored row is the one it
                -- replaces. A first change replaces what the site read.
                SELECT t.settings, t.own INTO stored, upserting FROM item_type_of(site, name) t;
                IF FOUND THEN
                    old_rules := item_unique_rules(stored);
                END IF;
            END IF;
        END IF;
    ELSE
        name := NEW.type;
        main_only := NEW.template;
        new_rules := item_unique_rules(NEW.settings);
        IF TG_OP = 'UPDATE' AND OLD.type = NEW.type THEN
            old_rules := item_unique_rules(OLD.settings);
        ELSE
            SELECT t.settings INTO stored FROM item_type t WHERE t.type = name;
            IF FOUND THEN
                old_rules := item_unique_rules(stored);
                upserting := TRUE;
            END IF;
        END IF;
    END IF;

    FOR field IN SELECT jsonb_object_keys(new_rules) LOOP
        CONTINUE WHEN old_rules -> field = new_rules -> field;
        IF NOT locked THEN
            PERFORM pg_advisory_xact_lock(hashtext('item_unique:' || name));
            locked := TRUE;
        END IF;
        IF EXISTS (
            SELECT 1 FROM (
                SELECT i.tenant_id, i.fields FROM item i WHERE i.type = name
                UNION ALL
                SELECT i.tenant_id, r.fields FROM stage_item_revision p
                JOIN item i ON i.id = p.item_id
                JOIN item_revision r ON r.id = p.revision_id
                WHERE i.type = name
            ) held
            WHERE CASE WHEN of_site THEN held.tenant_id = site
                       ELSE (NOT main_only OR held.tenant_id = main)
                            AND NOT EXISTS (SELECT 1 FROM site_item_type s
                                            WHERE s.tenant_id = held.tenant_id AND s.type = name) END
              AND COALESCE(held.fields -> field, 'null'::jsonb)
                  NOT IN ('null'::jsonb, '""'::jsonb, '[]'::jsonb)
        ) THEN
            RAISE EXCEPTION
                'field ''%'' of type ''%'' already holds values: unique can be turned on, or its rule changed, only for a field with none until the backfill that checks existing values comes (BG11p4b)',
                field, name
                USING ERRCODE = 'check_violation';
        END IF;
    END LOOP;

    -- The keys kept for a rule that went or changed go with it. On the insert
    -- half of an upsert the update half follows and does this.
    IF NOT upserting AND old_rules <> '{}'::jsonb THEN
        DELETE FROM item_unique u
        WHERE u.item_type = name
          AND CASE WHEN of_site THEN u.tenant_id = site
                   ELSE (NOT main_only OR u.tenant_id = main)
                        AND NOT EXISTS (SELECT 1 FROM site_item_type s
                                        WHERE s.tenant_id = u.tenant_id AND s.type = name) END
          AND old_rules ? u.field
          AND (new_rules -> u.field) IS DISTINCT FROM (old_rules -> u.field);
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER site_item_type_unique_guard ON site_item_type;
CREATE TRIGGER site_item_type_unique_guard BEFORE INSERT OR DELETE OR UPDATE OF settings, type
    ON site_item_type FOR EACH ROW EXECUTE FUNCTION item_unique_definition_guard();

-- ---------------------------------------------------------------------------
-- 3d. The grants that come and go with a type
-- ---------------------------------------------------------------------------

-- A site that has a type of its own by the name does not get the catalogue's, and
-- its owner may have taken the grant for its own back.
CREATE OR REPLACE FUNCTION grant_system_create(item_type TEXT) RETURNS VOID
LANGUAGE plpgsql AS $$
BEGIN
    -- As before: a deletion of sites takes this lock alone before any row.
    PERFORM pg_advisory_xact_lock_shared(96, 1);
    INSERT INTO role_permissions (role_id, permission)
    SELECT r.id, 'create ' || item_type || ' content'
    FROM roles r
    WHERE r.machine_name = 'system'
      AND (r.tenant_id IS NULL OR site_implicit_role_may_hold('create ' || item_type || ' content'))
      AND NOT EXISTS (
          SELECT 1 FROM site_item_type s
          WHERE s.tenant_id = COALESCE(r.tenant_id, '0193a5a0-0001-7000-8000-000000000001'::uuid)
            AND s.type = item_type)
    FOR KEY SHARE OF r
    ON CONFLICT DO NOTHING;
END;
$$;

-- A catalogue type is every site's, so every site's `system` role may create it;
-- a template is the main site's, and a site that gets a copy of it gets the
-- grant with the copy.
CREATE OR REPLACE FUNCTION item_type_grant_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind IN ('comment', 'tag') THEN
        RETURN NULL;
    END IF;
    IF NOT NEW.template THEN
        PERFORM grant_system_create(NEW.type);
        RETURN NULL;
    END IF;
    PERFORM pg_advisory_xact_lock_shared(96, 1);
    INSERT INTO role_permissions (role_id, permission)
    SELECT r.id, 'create ' || NEW.type || ' content'
    FROM roles r
    WHERE r.machine_name = 'system' AND r.tenant_id IS NULL
    FOR KEY SHARE OF r
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END;
$$;

-- A site that has a type of its own by the name keeps its grant.
CREATE OR REPLACE FUNCTION item_type_revoke_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(96, 1);
    DELETE FROM role_permissions rp
    USING roles r
    WHERE rp.role_id = r.id
      AND rp.permission = 'create ' || OLD.type || ' content'
      AND r.machine_name = 'system'
      AND NOT EXISTS (
          SELECT 1 FROM site_item_type s
          WHERE s.tenant_id = COALESCE(r.tenant_id, '0193a5a0-0001-7000-8000-000000000001'::uuid)
            AND s.type = OLD.type);
    RETURN NULL;
END;
$$;

-- ---------------------------------------------------------------------------
-- 3e. Files, tiles and translations
-- ---------------------------------------------------------------------------

CREATE OR REPLACE FUNCTION file_managed_delete_media() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.media_id IS NOT NULL THEN
        DELETE FROM item i
        WHERE i.id = OLD.media_id
          AND i.status = 0
          AND i.fields ->> (SELECT t.settings -> 'media' ->> 'source_field'
                            FROM item_type_of(i.tenant_id, i.type) t) = OLD.id::text
          AND (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) <= 1;
    END IF;
    RETURN OLD;
END;
$$;

CREATE OR REPLACE FUNCTION tile_item_has_a_menu() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    menu_name CONSTANT TEXT := COALESCE(NULLIF(NEW.fields->>'menu', ''), 'main');
BEGIN
    IF length(menu_name) <= 64
       AND COALESCE(jsonb_typeof(NEW.fields->'menu'), 'null') IN ('string', 'null')
       AND EXISTS (SELECT 1 FROM item_type_of(NEW.tenant_id, NEW.type) t
                   WHERE t.settings->'tile'->>'renderer' = 'menu') THEN
        PERFORM keep_menu(NEW.tenant_id, menu_name);
    END IF;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION translation_definitions(p_type TEXT, p_tenant UUID) RETURNS JSONB
LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN jsonb_typeof(d.fields) = 'array' THEN d.fields ELSE '[]' END
    FROM (SELECT (SELECT t.settings FROM item_type_of(p_tenant, p_type) t) -> 'fields' AS fields) d
$$;

-- The media type of the site `p_tenant` (the main site when null) for a family
-- of files, made in the catalogue when the site has none.
DROP FUNCTION media_type_ensure(TEXT);
CREATE FUNCTION media_type_ensure(family TEXT, p_tenant UUID DEFAULT NULL) RETURNS TEXT
LANGUAGE plpgsql AS $$
DECLARE
    needed RECORD;
    candidate TEXT;
    chosen TEXT;
    n INT := 1;
BEGIN
    SELECT * INTO STRICT needed FROM (VALUES
        ('image', 'Image', 'An image, with its alternative text.', 'image',
         ARRAY['file', 'alt', 'decorative', 'caption', 'credit', 'licence', 'width', 'height', 'mime', 'filesize']),
        ('document', 'Document', 'A file to download: a PDF, a spreadsheet, an archive.', 'file',
         ARRAY['file', 'description', 'credit', 'licence', 'mime', 'filesize']),
        ('video', 'Video', 'A video file.', 'video_file',
         ARRAY['file', 'caption', 'credit', 'licence', 'transcript', 'mime', 'filesize']),
        ('audio', 'Audio', 'An audio file.', 'audio_file',
         ARRAY['file', 'caption', 'credit', 'licence', 'transcript', 'mime', 'filesize'])
    ) AS t(name, label, description, source, fields) WHERE t.name = media_type_ensure.family;
    -- Two writes that need the same type: the second waits, then finds it.
    PERFORM pg_advisory_xact_lock(hashtext('trovato:media_type:' || needed.name));
    SELECT t.type INTO chosen FROM item_types_of(p_tenant) t
    WHERE t.kind = 'media' AND t.settings -> 'media' ->> 'source' = needed.source
      AND t.settings -> 'media' ->> 'source_field' IS NOT NULL
    ORDER BY t.type <> needed.name, t.type <> 'media_' || needed.name, t.type LIMIT 1;
    IF FOUND THEN
        RETURN chosen;
    END IF;
    candidate := needed.name;
    LOOP
        IF NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = candidate)
           AND NOT EXISTS (SELECT 1 FROM site_item_type s WHERE s.type = candidate
                           AND s.tenant_id = COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)) THEN
            INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind)
            SELECT candidate,
                   needed.label || CASE WHEN candidate = needed.name THEN '' ELSE ' (media)' END,
                   needed.description, TRUE, 'Name', 'trovato_media',
                   jsonb_build_object(
                       'fields', (SELECT jsonb_agg(f.def ORDER BY n.ord)
                                  FROM unnest(needed.fields) WITH ORDINALITY AS n(name, ord)
                                  JOIN (VALUES
                                      ('file', '{"field_name": "file", "field_type": "File", "label": "File", "required": true, "cardinality": 1, "settings": {}}'::jsonb),
                                      ('alt', '{"field_name": "alt", "field_type": {"Text": {"max_length": 1024}}, "label": "Alternative text", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
                                      ('decorative', '{"field_name": "decorative", "field_type": "Boolean", "label": "Decorative", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
                                      ('caption', '{"field_name": "caption", "field_type": "TextLong", "label": "Caption", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
                                      ('description', '{"field_name": "description", "field_type": "TextLong", "label": "Description", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
                                      ('credit', '{"field_name": "credit", "field_type": {"Text": {"max_length": null}}, "label": "Credit", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
                                      ('licence', '{"field_name": "licence", "field_type": "List", "label": "Licence", "required": false, "cardinality": 1, "settings": {"allowed_values": [{"key": "all_rights_reserved", "label": "All rights reserved"}, {"key": "cc_by", "label": "CC BY 4.0"}, {"key": "cc_by_sa", "label": "CC BY-SA 4.0"}, {"key": "cc0", "label": "CC0 (public domain)"}]}}'::jsonb),
                                      ('transcript', '{"field_name": "transcript", "field_type": "TextLong", "label": "Transcript", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
                                      ('width', '{"field_name": "width", "field_type": "Integer", "label": "Width", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb),
                                      ('height', '{"field_name": "height", "field_type": "Integer", "label": "Height", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb),
                                      ('mime', '{"field_name": "mime", "field_type": {"Text": {"max_length": 255}}, "label": "MIME type", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb),
                                      ('filesize', '{"field_name": "filesize", "field_type": "Integer", "label": "File size", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb)
                                  ) AS f(name, def) ON f.name = n.name),
                       'media', jsonb_build_object('source', needed.source, 'source_field', 'file')
                   ) || CASE WHEN needed.name = 'image' THEN
                       '{"rules": [{"required_when": {"field": "alt", "when": [
                            {"field": "decorative", "equals": ""},
                            {"field": "status", "equals": "1"}]}}]}'::jsonb
                       ELSE '{}'::jsonb END,
                   'media'
            ON CONFLICT DO NOTHING;
            IF FOUND THEN
                RETURN candidate;
            END IF;
        END IF;
        candidate := 'media_' || needed.name || CASE WHEN n = 1 THEN '' ELSE '_' || n END;
        n := n + 1;
    END LOOP;
END
$$;

-- ---------------------------------------------------------------------------
-- 3f. Search
-- ---------------------------------------------------------------------------

-- The search weights are kept by a type's name, for every site that has a type of
-- it. They go with the last one, not with the row of `item_type`: a site goes on
-- using them for its copy of a template the main site deletes.
--
-- Two transactions that delete the last two types of a name, or one that deletes
-- the last while another adds a weight, do not see each other's rows. So they
-- take turns at a lock of the name, and look only once they have it: each
-- statement of these functions sees what was committed before it. A deletion
-- takes the lock after the type's rows. One that deletes several types, which is
-- a deletion of sites, holds (96, 1) alone, whose shared side every other
-- deletion of a type takes first, so no two wait for each other's names. A
-- weight's writer holds the lock of one name and then waits for nothing but the
-- weight's row.
ALTER TABLE search_field_config DROP CONSTRAINT search_field_config_bundle_fkey;

CREATE FUNCTION search_weights_have_a_type() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(hashtextextended('search_weights:' || NEW.bundle, 0));
    IF NOT EXISTS (SELECT 1 FROM item_type WHERE type = NEW.bundle)
       AND NOT EXISTS (SELECT 1 FROM site_item_type WHERE type = NEW.bundle) THEN
        RAISE EXCEPTION 'no site has an item type %', NEW.bundle
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER search_weights_have_a_type BEFORE INSERT OR UPDATE OF bundle ON search_field_config
    FOR EACH ROW EXECUTE FUNCTION search_weights_have_a_type();

CREATE FUNCTION search_weights_go_with_the_last_type() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('search_weights:' || OLD.type, 0));
    DELETE FROM search_field_config
    WHERE bundle = OLD.type
      AND NOT EXISTS (SELECT 1 FROM item_type WHERE type = OLD.type)
      AND NOT EXISTS (SELECT 1 FROM site_item_type WHERE type = OLD.type);
    RETURN NULL;
END;
$$;
CREATE TRIGGER search_weights_go_with_the_last_type AFTER DELETE ON item_type
    FOR EACH ROW EXECUTE FUNCTION search_weights_go_with_the_last_type();
CREATE TRIGGER search_weights_go_with_the_last_type AFTER DELETE ON site_item_type
    FOR EACH ROW EXECUTE FUNCTION search_weights_go_with_the_last_type();

-- The search vector of an item, by the settings its own site's type has. The
-- caller names the site where it has the row at hand; without it the item's own
-- is read, and an item not stored yet is the main site's.
-- Otherwise as 20270102050213_media_library_words.sql has it, which this replaces.
DROP FUNCTION item_search_vector(UUID, TEXT, TEXT, JSONB);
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
            -- through `search_field_config` (an admin can give any field name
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
        names AS (
            SELECT field_name, kind, allowed_values FROM declared
            UNION
            SELECT c.field_name, COALESCE(fk.kind, 'text') AS kind, fk.allowed_values
            FROM search_field_config c
            LEFT JOIN field_kinds fk ON fk.field_name = c.field_name
            WHERE c.bundle = p_type
              AND COALESCE(fk.kind, 'text') <> 'telephone'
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
        LEFT JOIN search_field_config c
            ON c.bundle = p_type AND c.field_name = n.field_name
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

CREATE OR REPLACE FUNCTION item_search_update() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.search_vector := item_search_vector(NEW.id, NEW.type, NEW.title, NEW.fields, NEW.tenant_id);
    RETURN NEW;
END;
$$;

DROP TRIGGER trg_item_search ON item;
CREATE TRIGGER trg_item_search BEFORE INSERT OR UPDATE OF title, fields, type, tenant_id ON item
    FOR EACH ROW EXECUTE FUNCTION item_search_update();

-- ---------------------------------------------------------------------------
-- 4. Every item has a type on its site
-- ---------------------------------------------------------------------------

DO $$
DECLARE
    missing TEXT;
BEGIN
    SELECT string_agg(format('%s item(s) of type %s on the site %s', n, m.type, m.site), '; '
                      ORDER BY m.site, m.type)
    INTO missing
    FROM (SELECT i.type, COALESCE(b.machine_name, i.tenant_id::text) AS site, count(*) AS n
          FROM (SELECT DISTINCT tenant_id, type FROM item) d
          JOIN item i ON i.tenant_id = d.tenant_id AND i.type = d.type
          LEFT JOIN tenant b ON b.id = d.tenant_id
          WHERE NOT EXISTS (SELECT 1 FROM item_type_of(d.tenant_id, d.type))
          GROUP BY 1, 2) m;
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION 'items have a type their site does not have: %', missing
            USING HINT = 'This migration changed nothing; those before it in this run are committed. Make the type, or delete the items, and run the migrations again (UPGRADING.md).';
    END IF;
END
$$;
