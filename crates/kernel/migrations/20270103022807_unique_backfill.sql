-- BG11 part 4b: a field that already holds values can become unique.
--
-- Turning `unique` on, or changing its rule, for a field with values starts a check: a
-- row of `item_unique_check`. The kernel's jobs (`content::unique_check`) walk the items
-- and claim every value in `item_unique`, in batches, while every write claims beside
-- them. Only when all is claimed, and nothing was held twice, is the setting stored.
--
-- Adds only. The previous release never reads the new tables, and its own attempt to turn
-- `unique` on for a field with values is refused as before: only a writer that says so
-- (`trovato.unique_check`) starts a check.

-- One check of one field: of a site's own type, or (`tenant_id` NULL) of the row of
-- `item_type`, for every site that reads it. It holds no value of an item.
CREATE TABLE item_unique_check (
    id         UUID        PRIMARY KEY,
    tenant_id  UUID        REFERENCES tenant(id) ON DELETE CASCADE,
    item_type  VARCHAR(32) NOT NULL,
    field      VARCHAR(64) NOT NULL,
    -- What decides the keys, as `item_unique_rules` gives it, and `unique` as asked for.
    rule       JSONB       NOT NULL,
    asked      JSONB       NOT NULL,
    -- `checking`; `duplicates` when values were held twice; `stopping` once it was
    -- cancelled, until its claims are gone.
    state      TEXT        NOT NULL DEFAULT 'checking'
               CHECK (state IN ('checking', 'duplicates', 'stopping')),
    -- Claims of an earlier check, or of this one once it ended, are still to be deleted.
    -- Until they are, a check that is to start claims nothing, nor does a save for it.
    clearing   BOOLEAN     NOT NULL DEFAULT TRUE,
    -- The walk: the site and item it reached, and whether it reached the end.
    at_site    UUID,
    at_item    UUID,
    walked     BOOLEAN     NOT NULL DEFAULT FALSE,
    checked    BIGINT      NOT NULL DEFAULT 0,
    -- How many values are held twice, by site.
    found      JSONB       NOT NULL DEFAULT '{}',
    started    TIMESTAMPTZ NOT NULL DEFAULT now(),
    ended      TIMESTAMPTZ,
    UNIQUE NULLS NOT DISTINCT (item_type, tenant_id, field)
);

-- The items that hold the first hundred of those values of each site. Which value is read
-- from the items when the list is shown.
CREATE TABLE item_unique_duplicate (
    check_id  UUID NOT NULL REFERENCES item_unique_check(id) ON DELETE CASCADE,
    tenant_id UUID NOT NULL,
    value_no  INT  NOT NULL,
    item_id   UUID NOT NULL,
    PRIMARY KEY (check_id, tenant_id, value_no, item_id)
);

-- The number of a claimed value that another item holds too, while a check runs.
ALTER TABLE item_unique ADD COLUMN contested INT;

-- Whether the type `p_type` of `p_own` (the row of `item_type` when NULL) is the one the
-- site `p_tenant` reads.
CREATE FUNCTION item_unique_reads(p_own UUID, p_type TEXT, p_tenant UUID) RETURNS BOOLEAN
LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN p_own IS NOT NULL THEN p_tenant = p_own
        ELSE NOT EXISTS (SELECT 1 FROM site_item_type s
                         WHERE s.tenant_id = p_tenant AND s.type = p_type)
             AND (p_tenant = '0193a5a0-0001-7000-8000-000000000001'
                  OR NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = p_type AND t.template))
        END
$$;

-- Take `item_unique:<type>` alone until the transaction ends. Every save of the type that
-- comes while this waits queues behind it, so it gives up after half a second (sooner when
-- the writer asks for it) with `lock_not_available`, and its writer says to try again.
CREATE FUNCTION item_unique_alone(p_type TEXT) RETURNS VOID
LANGUAGE plpgsql AS $$
DECLARE
    was TEXT := current_setting('lock_timeout');
BEGIN
    IF was = '0' THEN
        PERFORM set_config('lock_timeout', '500ms', true);
    END IF;
    PERFORM pg_advisory_xact_lock(hashtext('item_unique:' || p_type));
    IF was = '0' THEN
        PERFORM set_config('lock_timeout', was, true);
    END IF;
END;
$$;

-- Whether the field `p_field` of that type still has claims.
CREATE FUNCTION item_unique_claimed(p_own UUID, p_type TEXT, p_field TEXT) RETURNS BOOLEAN
LANGUAGE sql STABLE AS $$
    SELECT EXISTS (SELECT 1 FROM tenant t
        WHERE (p_own IS NULL OR t.id = p_own)
          AND EXISTS (SELECT 1 FROM item_unique u
                      WHERE u.tenant_id = t.id AND u.item_type = p_type AND u.field = p_field)
          AND item_unique_reads(p_own, p_type, t.id))
$$;

-- `settings` with `constraints.unique` of the field `p_field` set to `p_unique`, or taken
-- away when that is NULL, and with it `constraints` when nothing else is in it.
CREATE FUNCTION item_unique_set(settings JSONB, p_field TEXT, p_unique JSONB) RETURNS JSONB
LANGUAGE sql IMMUTABLE AS $$
    SELECT jsonb_set(settings, '{fields}', (
        SELECT jsonb_agg(CASE
            WHEN f ->> 'field_name' IS DISTINCT FROM p_field THEN f
            WHEN p_unique IS NULL THEN
                CASE WHEN (f #> '{settings,constraints}') - 'unique' = '{}'::jsonb
                     THEN f #- '{settings,constraints}'
                     ELSE f #- '{settings,constraints,unique}' END
            ELSE f || jsonb_build_object('settings',
                CASE WHEN jsonb_typeof(f -> 'settings') = 'object'
                     THEN f -> 'settings' ELSE '{}'::jsonb END
                || jsonb_build_object('constraints',
                    CASE WHEN jsonb_typeof(f #> '{settings,constraints}') = 'object'
                         THEN f #> '{settings,constraints}' ELSE '{}'::jsonb END
                    || jsonb_build_object('unique', p_unique)))
            END ORDER BY n)
        FROM jsonb_array_elements(settings -> 'fields') WITH ORDINALITY AS x(f, n)))
$$;

-- As `20270102074703` left it, and now with checks. Whatever writes a type:
--
-- * `unique` is turned on, or its rule changed, at once for a field with no value, and for
--   one whose check has claimed every value and found none twice. For any other field the
--   writer that says `trovato.unique_check` (`keep` or `replace`) starts a check, and the
--   definition is stored without `unique`; any other writer is refused.
-- * A check goes when its field does, when the field's kind changes, and when a writer
--   that gives the whole definition (`replace`) no longer asks for `unique`, or one names
--   the field as not to be unique (`trovato.unique_check_stop`).
--
-- Either, and asking for what a check that runs is for, sets
-- `trovato.unique_check_changed`, so that the writer knows it must commit, though the
-- definition may be as it was.
--
-- Locks, in this order: the type's row (the writer's), its checks, and
-- `hashtext('item_unique:' || type)` alone. A write of an item takes that last one shared
-- and then reads the definition and the checks: it either commits before a check starts,
-- and is walked, or sees the check, and claims.
CREATE OR REPLACE FUNCTION item_unique_definition_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    main CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    of_site CONSTANT BOOLEAN := TG_TABLE_NAME = 'site_item_type';
    mode TEXT := COALESCE(current_setting('trovato.unique_check', true), '');
    site UUID;
    main_only BOOLEAN := FALSE;
    name TEXT;
    old_rules JSONB := '{}'::jsonb;
    new_rules JSONB := '{}'::jsonb;
    stored JSONB;
    own BOOLEAN;
    f TEXT;
    chk item_unique_check;
    changed BOOLEAN := FALSE;
    asked TEXT[] := '{}';
    newly TEXT[] := '{}';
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
                DELETE FROM item_unique_check c WHERE c.item_type = name AND c.tenant_id = site;
                RETURN OLD;
            END IF;
        ELSE
            site := NEW.tenant_id;
            name := NEW.type;
            new_rules := item_unique_rules(NEW.settings);
            IF TG_OP = 'UPDATE' AND OLD.type = NEW.type THEN
                old_rules := item_unique_rules(OLD.settings);
            ELSE
                -- An upsert fires this for the insert first: the update that follows
                -- does the work, on the row held here.
                PERFORM 1 FROM site_item_type s WHERE s.tenant_id = site AND s.type = name
                    FOR KEY SHARE;
                IF FOUND THEN
                    RETURN NEW;
                END IF;
                -- A first change replaces what the site read.
                SELECT t.settings, t.own INTO stored, own FROM item_type_of(site, name) t;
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
            PERFORM 1 FROM item_type t WHERE t.type = name FOR KEY SHARE;
            IF FOUND THEN
                RETURN NEW;
            END IF;
        END IF;
    END IF;

    PERFORM 1 FROM item_unique_check c
        WHERE c.item_type = name AND (c.tenant_id = site OR c.tenant_id IS NULL)
        ORDER BY c.id FOR UPDATE;

    IF TG_OP = 'DELETE' THEN
        -- The site reads the shared row again: what its own type's checks claimed goes
        -- with them, and a check of the shared row starts over with this site's items.
        IF EXISTS (SELECT 1 FROM item_unique_check c
                   WHERE c.item_type = name AND (c.tenant_id = site OR c.tenant_id IS NULL)) THEN
            PERFORM item_unique_alone(name);
            DELETE FROM item_unique u USING item_unique_check c
                WHERE c.item_type = name AND c.tenant_id = site
                  AND u.item_type = name AND u.tenant_id = site AND u.field = c.field;
            DELETE FROM item_unique_check c WHERE c.item_type = name AND c.tenant_id = site;
            UPDATE item_unique_check c
                SET clearing = TRUE, at_site = NULL, at_item = NULL, walked = FALSE, checked = 0,
                    found = '{}'
                WHERE c.item_type = name AND c.tenant_id IS NULL AND c.state = 'checking';
            DELETE FROM item_unique_duplicate d USING item_unique_check c
                WHERE d.check_id = c.id AND c.item_type = name AND c.tenant_id IS NULL
                  AND c.state = 'checking';
        END IF;
    END IF;

    FOR f IN SELECT jsonb_object_keys(new_rules) LOOP
        CONTINUE WHEN old_rules -> f = new_rules -> f;
        SELECT * INTO chk FROM item_unique_check c
            WHERE c.item_type = name AND c.tenant_id IS NOT DISTINCT FROM site AND c.field = f;
        PERFORM item_unique_alone(name);
        -- Every value is claimed, by the walk or by the write that brought it. A site that
        -- has its own type since is no matter of the shared row's.
        IF chk.state = 'checking' AND chk.walked AND chk.rule = new_rules -> f
            AND NOT EXISTS (SELECT 1 FROM jsonb_object_keys(chk.found) t
                            WHERE item_unique_reads(site, name, t::uuid)) THEN
            CONTINUE;
        END IF;
        IF NOT EXISTS (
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
              AND COALESCE(held.fields -> f, 'null'::jsonb)
                  NOT IN ('null'::jsonb, '""'::jsonb, '[]'::jsonb)
        ) THEN
            -- No value, so no claim: one left by a check that was stopped, or by a save
            -- under way while the field stopped being unique, would refuse its value.
            DELETE FROM item_unique u
                WHERE u.item_type = name AND u.field = f
                  AND CASE WHEN of_site THEN u.tenant_id = site
                           ELSE item_unique_reads(NULL, name, u.tenant_id) END;
            CONTINUE;
        END IF;
        IF TG_OP = 'DELETE' THEN
            RAISE EXCEPTION
                'field ''%'' of type ''%'' is unique in the type as shipped, and this site holds values nobody checked: make the field unique on this site first',
                f, name USING ERRCODE = 'check_violation';
        END IF;
        IF mode NOT IN ('keep', 'replace') THEN
            RAISE EXCEPTION
                'field ''%'' of type ''%'' already holds values, which have to be checked before it can be unique: turn unique on in the admin or with trovato config import',
                f, name USING ERRCODE = 'check_violation';
        END IF;

        -- The check takes the field from here, and the definition is stored without it.
        IF chk.rule = new_rules -> f
            AND (chk.state = 'checking' OR (mode = 'keep' AND chk.state = 'duplicates')) THEN
            -- It may be the one a site's copy made in this transaction came with. The site
            -- asks for it itself, so the copy stays, whatever becomes of the shared one.
            changed := TRUE;
        ELSE
            DELETE FROM item_unique_check WHERE id = chk.id;
            INSERT INTO item_unique_check (id, tenant_id, item_type, field, rule, asked)
            VALUES (gen_random_uuid(), site, name, f, new_rules -> f,
                    (SELECT x #> '{settings,constraints,unique}'
                     FROM jsonb_array_elements(NEW.settings -> 'fields') x
                     WHERE x ->> 'field_name' = f LIMIT 1));
            newly := newly || f;
            changed := TRUE;
        END IF;
        NEW.settings := item_unique_set(NEW.settings, f, NULL);
        new_rules := new_rules - f;
        asked := asked || f;
    END LOOP;

    -- The keys kept for a rule that went or changed go with it. Where a check is to find
    -- those of the new rule, it deletes the old ones first, in the background: this
    -- holds the type's lock, and saves wait for it.
    IF old_rules <> '{}'::jsonb THEN
        DELETE FROM item_unique u
        WHERE u.item_type = name
          AND CASE WHEN of_site THEN u.tenant_id = site
                   ELSE (NOT main_only OR u.tenant_id = main)
                        AND NOT EXISTS (SELECT 1 FROM site_item_type s
                                        WHERE s.tenant_id = u.tenant_id AND s.type = name) END
          AND old_rules ? u.field
          AND NOT (u.field = ANY (asked))
          AND (new_rules -> u.field) IS DISTINCT FROM (old_rules -> u.field);
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    -- With nothing left to delete the check starts at once, and so do the claims of saves.
    UPDATE item_unique_check c SET clearing = FALSE
        WHERE c.item_type = name AND c.tenant_id IS NOT DISTINCT FROM site
          AND c.field = ANY (newly) AND NOT item_unique_claimed(site, name, c.field);

    -- Done: the field is unique.
    DELETE FROM item_unique_check c
        WHERE c.item_type = name AND c.tenant_id IS NOT DISTINCT FROM site AND new_rules ? c.field;
    -- Stopped: the claims go in the background.
    FOR chk IN SELECT * FROM item_unique_check c
        WHERE c.item_type = name AND c.tenant_id IS NOT DISTINCT FROM site
          AND c.state <> 'stopping' LOOP
        CONTINUE WHEN chk.field = ANY (asked);
        IF mode = 'replace'
            OR chk.field = current_setting('trovato.unique_check_stop', true)
            OR NOT EXISTS (
            SELECT 1 FROM jsonb_array_elements(
                CASE WHEN jsonb_typeof(NEW.settings -> 'fields') = 'array'
                     THEN NEW.settings -> 'fields' ELSE '[]'::jsonb END) x
            WHERE x ->> 'field_name' = chk.field
              AND chk.rule ->> 'kind' = CASE jsonb_typeof(x -> 'field_type')
                  WHEN 'string' THEN x ->> 'field_type'
                  WHEN 'object' THEN (SELECT min(k) FROM jsonb_object_keys(x -> 'field_type') k) END
        ) THEN
            PERFORM item_unique_alone(name);
            UPDATE item_unique_check SET state = 'stopping', clearing = TRUE, at_site = NULL
                WHERE id = chk.id;
            changed := TRUE;
        END IF;
    END LOOP;
    -- A site's first change of a type whose shared row is being checked: the site's items
    -- are its own type's now, and are checked for that.
    IF of_site AND TG_OP = 'INSERT' AND own IS FALSE THEN
        INSERT INTO item_unique_check (id, tenant_id, item_type, field, rule, asked)
        SELECT gen_random_uuid(), site, name, c.field, c.rule, c.asked
        FROM item_unique_check c
        WHERE c.item_type = name AND c.tenant_id IS NULL AND c.state = 'checking'
        ON CONFLICT DO NOTHING;
    END IF;
    IF changed AND mode <> '' THEN
        PERFORM set_config('trovato.unique_check_changed', 'yes', true);
    END IF;
    RETURN NEW;
END;
$$;

-- What a name no longer stands for is checked no more: a type deleted or renamed, and a
-- template that became the catalogue's, which other sites read from then on.
CREATE FUNCTION item_unique_check_gone() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND OLD.type = NEW.type AND OLD.template = NEW.template THEN
        RETURN NULL;
    END IF;
    DELETE FROM item_unique_check c WHERE c.item_type = OLD.type AND c.tenant_id IS NULL;
    RETURN NULL;
END;
$$;
CREATE TRIGGER item_type_unique_check_gone AFTER DELETE OR UPDATE OF type, template ON item_type
    FOR EACH ROW EXECUTE FUNCTION item_unique_check_gone();
