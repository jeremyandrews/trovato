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

-- ---------------------------------------------------------------------------
-- Waiting for somebody else
-- ---------------------------------------------------------------------------

-- Who holds one of `p_tables` in a way a writer's lock on the whole table waits for, or one
-- of `p_alone` in any way. A transaction is its `virtualtransaction`: one connection runs
-- many. `vacuum`: it holds nothing but what a vacuum takes.
CREATE FUNCTION stage_lock_holders(p_tables TEXT[], p_alone TEXT[])
RETURNS TABLE (holder TEXT, pid INT, tables TEXT[], vacuum BOOLEAN) LANGUAGE sql VOLATILE AS $$
    SELECT l.virtualtransaction, min(l.pid), array_agg(DISTINCT l.relation::regclass::text),
           bool_and(l.mode = 'ShareUpdateExclusiveLock')
    FROM pg_locks l
    WHERE l.locktype = 'relation' AND l.granted AND l.pid IS DISTINCT FROM pg_backend_pid()
      AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
      AND ((l.relation = ANY (p_tables::regclass[])
            AND l.mode NOT IN ('AccessShareLock', 'RowShareLock'))
           OR l.relation = ANY (p_alone::regclass[]))
    GROUP BY l.virtualtransaction
$$;

-- Names `p_pids` for the log. What a session does is only shown to a role that may read it:
-- its process id always is.
CREATE FUNCTION stage_processes(p_pids INT[]) RETURNS TEXT LANGUAGE sql VOLATILE AS $$
    SELECT COALESCE(string_agg(
        CASE WHEN p.pid IS NULL THEN 'a prepared transaction'
             ELSE concat('process ', p.pid,
                 ' (' || NULLIF(concat_ws(', ', COALESCE(NULLIF(a.application_name, ''), a.backend_type),
                     'its transaction open since ' || to_char(a.xact_start, 'YYYY-MM-DD HH24:MI:SS')), '') || ')')
        END, ', '), 'short transactions, one after another')
    FROM unnest(p_pids) AS p(pid) LEFT JOIN pg_stat_activity a ON a.pid = p.pid
$$;

-- Asks once for `p_tables` against writers and `p_alone` against everybody, `p_first` before
-- the others, and lets go of all when it does not get them.
--
-- A save that waits for a table this has, and has one this waits for, is ended by the
-- database when it has waited for `deadlock_timeout`. So all of it takes half of that at
-- most. With `p_wait` it waits that long for the first table, with nothing in its hands, and
-- goes on only when no transaction in the queue behind it holds anything.
CREATE FUNCTION stage_tables_ask(p_tables TEXT[], p_alone TEXT[], p_first TEXT, p_wait INT DEFAULT NULL)
RETURNS BOOLEAN LANGUAGE plpgsql AS $$
DECLARE
    half CONSTANT INT := (SELECT LEAST(500, GREATEST(setting::int / 2, 1)) FROM pg_settings
                          WHERE name = 'deadlock_timeout');
    before CONSTANT TEXT := current_setting('lock_timeout');
    began TIMESTAMPTZ := clock_timestamp();
    t TEXT;
BEGIN
    FOREACH t IN ARRAY p_first || array_remove(p_tables || p_alone, p_first) LOOP
        PERFORM set_config('lock_timeout', CASE WHEN t = p_first AND p_wait IS NOT NULL THEN p_wait
            ELSE GREATEST(half - (extract(epoch FROM clock_timestamp() - began) * 1000)::int, 1) END || 'ms', true);
        EXECUTE format('LOCK TABLE %s IN %s MODE', t::regclass,
            CASE WHEN t = ANY (p_alone) THEN 'ACCESS EXCLUSIVE' ELSE 'SHARE ROW EXCLUSIVE' END);
        IF t = p_first AND p_wait IS NOT NULL THEN
            began := clock_timestamp();
            IF EXISTS (SELECT 1 FROM pg_locks w WHERE w.relation = t::regclass AND NOT w.granted
                         AND w.database = (SELECT oid FROM pg_database WHERE datname = current_database())
                         AND (EXISTS (SELECT 1 FROM pg_locks x WHERE x.granted AND x.locktype = 'transactionid'
                                        AND x.virtualtransaction = w.virtualtransaction)
                              OR w.virtualtransaction IN (SELECT holder FROM stage_lock_holders(p_tables, p_alone)))) THEN
                RAISE EXCEPTION USING ERRCODE = 'lock_not_available';
            END IF;
        END IF;
    END LOOP;
    PERFORM set_config('lock_timeout', before, true);
    RETURN TRUE;
EXCEPTION WHEN lock_not_available OR deadlock_detected THEN
    RETURN FALSE;
END;
$$;

-- Takes `p_tables` against writers and `p_alone` against everybody, all together, until the
-- transaction ends, or gives up with `lock_not_available` after some seconds. `migrate` then
-- starts the file again, twenty times in all. It has to be a new transaction: an index built
-- concurrently waits for every older one to end, and neither would see the other wait.
--
-- It asks only when every transaction that was in the way at its last look has ended, so
-- behind a long one it keeps no save waiting. With writers that overlap one is always there.
-- So after five seconds it asks anyway, for longer than an ordinary transaction takes, and
-- than a vacuum the database started by itself goes on before it gives way. It does not when
-- one that writes was there all the time: that one would not end either.
CREATE FUNCTION stage_tables_lock(p_tables TEXT[], p_alone TEXT[]) RETURNS VOID
LANGUAGE plpgsql AS $$
DECLARE
    began CONSTANT TIMESTAMPTZ := clock_timestamp();
    stayed TEXT[];
    seen TEXT[];
    holders TEXT[];
    pids INT[];
    held TEXT[];
    first TEXT;
    may BOOLEAN;
    what TEXT;
BEGIN
    LOOP
        SELECT COALESCE(array_agg(h.holder), '{}') INTO holders FROM stage_lock_holders(p_tables, p_alone) h;
        stayed := CASE WHEN seen IS NULL THEN holders
                       ELSE ARRAY(SELECT unnest(stayed) INTERSECT SELECT unnest(holders)) END;
        IF NOT holders && COALESCE(seen, holders)
           AND stage_tables_ask(p_tables, p_alone, p_tables[1]) THEN
            RETURN;
        END IF;
        seen := holders;
        EXIT WHEN clock_timestamp() - began > interval '5 seconds';
        PERFORM pg_sleep(0.2);
    END LOOP;

    -- The first table to ask for: one a vacuum is on, else the first somebody holds.
    SELECT COALESCE((array_agg(x.t ORDER BY h.vacuum DESC, array_position(p_tables || p_alone, x.t)))[1], p_tables[1]),
           COALESCE(bool_and(h.vacuum) FILTER (WHERE h.holder = ANY (stayed)), TRUE)
      INTO first, may
    FROM stage_lock_holders(p_tables, p_alone) h, unnest(h.tables) AS x(t);
    IF may AND stage_tables_ask(p_tables, p_alone, first,
           (SELECT LEAST(setting::int + 1000, 5000) FROM pg_settings WHERE name = 'deadlock_timeout')) THEN
        RETURN;
    END IF;

    SELECT array_agg(DISTINCT h.pid), array_agg(DISTINCT x.t ORDER BY x.t) INTO pids, held
    FROM stage_lock_holders(p_tables, p_alone) h, unnest(h.tables) AS x(t)
    WHERE h.holder = ANY (stayed);
    what := format('the upgrade waited %s s to lock %s, held by %s',
        round(extract(epoch FROM clock_timestamp() - began)),
        array_to_string(COALESCE(held, p_tables || p_alone), ', '), stage_processes(pids));
    RAISE WARNING '%. Nothing of this file is done. It is tried again until the last try has failed', what;
    RAISE EXCEPTION '%', what USING ERRCODE = 'lock_not_available',
        HINT = 'Nothing of this file is done, and what the files before it did stays. End that process or wait for it, and run the upgrade again.';
END;
$$;

-- Every table a trigger below goes on.
SELECT stage_tables_lock(
    ARRAY['item', 'item_revision', 'item_reference', 'item_unique', 'url_alias', 'file_managed',
          'stage_item_revision', 'stage_deletion', 'config_stage_association',
          'stage_retired_copy_translation', 'category', 'category_tag', 'stage_config', 'tenant'],
    ARRAY['stage_publish']);

-- A stage was always the network's. One whose row names a site, as a tag somebody made on
-- that site and gave a stage's settings by hand, is the main site's from now on.
-- Of several with one slug the first keeps it.
UPDATE category_tag t SET tenant_id = '0193a5a0-0001-7000-8000-000000000001',
    slug = CASE WHEN m.n = 1 AND NOT EXISTS (
                    SELECT 1 FROM category_tag o
                    WHERE o.tenant_id = '0193a5a0-0001-7000-8000-000000000001'
                      AND o.category_id = t.category_id AND o.slug = t.slug)
                THEN t.slug END
FROM (SELECT x.id, row_number() OVER (PARTITION BY x.category_id, x.slug ORDER BY x.id) AS n
      FROM category_tag x JOIN stage_config c ON c.tag_id = x.id
      WHERE x.tenant_id <> '0193a5a0-0001-7000-8000-000000000001') m
WHERE m.id = t.id;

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

-- Whether `p_new` is the copy the upgrade made of `p_old`: a row that goes from one to the
-- other has changed its stage's name for it and nothing else. The checks on what a row may
-- hold in a stage pass it by: what they refuse now was stored before they came, and stays
-- as it is (UPGRADING.md names the kinds).
CREATE FUNCTION stage_became_its_copy(p_old UUID, p_new UUID) RETURNS BOOLEAN
LANGUAGE sql STABLE AS $$
    SELECT EXISTS (SELECT 1 FROM site_stage WHERE tag_id = p_new AND copied_from = p_old)
$$;

-- The name a copy has on its site. The access rules know Live by its name, so a renamed
-- Live's old name is no other stage's, and `live_stage` may be taken. A stage whose
-- settings are gone has none: nobody but an administrator reads what is in it.
CREATE FUNCTION copied_stage_name(p_copy UUID, p_name TEXT) RETURNS TEXT LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN p_name IS NULL THEN 'stage_' || replace(p_copy::text, '-', '')
        WHEN p_name <> 'live' THEN p_name
        WHEN EXISTS (SELECT 1 FROM stage_config WHERE machine_name = 'live_stage')
            THEN 'live_' || replace(p_copy::text, '-', '')
        ELSE 'live_stage' END
$$;

-- `p_slug`, unless another tag of the site's stages has it.
CREATE FUNCTION free_stage_slug(p_site UUID, p_slug TEXT) RETURNS TEXT LANGUAGE sql STABLE AS $$
    SELECT p_slug WHERE NOT EXISTS (SELECT 1 FROM category_tag
        WHERE tenant_id = p_site AND category_id = 'stages' AND slug = p_slug)
$$;

-- The stages a move of the main site's editorial workflow is between, read as the kernel
-- reads it (`models/workflow.rs`): a setting with one move that cannot be read is no
-- workflow, and a move that names no stage, no permission or one stage twice is none.
CREATE FUNCTION editorial_stages() RETURNS SETOF UUID LANGUAGE sql STABLE AS $$
    WITH setting AS (
        SELECT CASE WHEN jsonb_typeof(value) = 'object' THEN value -> 'transitions'
                    WHEN jsonb_typeof(value) = 'array' AND jsonb_array_length(value) = 1
                    THEN value -> 0 END AS moves
        FROM site_config
        WHERE key = 'workflow.editorial' AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'
    ), move AS (
        SELECT CASE WHEN jsonb_typeof(m) = 'object'
                    THEN jsonb_build_array(m -> 'from', m -> 'to', m -> 'permission',
                                           COALESCE(m -> 'label', '""'))
                    WHEN jsonb_typeof(m) = 'array' AND jsonb_array_length(m) = 3 THEN m || '[""]'
                    WHEN jsonb_typeof(m) = 'array' AND jsonb_array_length(m) = 4 THEN m
               END AS m
        FROM setting, jsonb_array_elements(
            CASE WHEN jsonb_typeof(moves) = 'array' THEN moves ELSE '[]' END) AS x(m)
    ), readable AS (
        SELECT COALESCE(bool_and(m IS NOT NULL AND (
            SELECT bool_and(jsonb_typeof(word) = 'string') FROM jsonb_array_elements(m) AS w(word))),
            FALSE) AS yes
        FROM move
    )
    SELECT DISTINCT s.id FROM move
    JOIN stage_config a ON a.machine_name = m ->> 0
    JOIN stage_config b ON b.machine_name = m ->> 1
    CROSS JOIN LATERAL (VALUES (a.tag_id), (b.tag_id)) AS s(id)
    WHERE (SELECT yes FROM readable) AND a.tag_id <> b.tag_id AND m ->> 2 ~ '[^[:space:]]'
      AND s.id <> '0193a5a0-0000-7000-8000-000000000001'
$$;

-- `p_list` when it is a list: a record of an earlier release, or one written by hand, can
-- hold something else there, which names nothing.
CREATE FUNCTION json_list(p_list JSONB) RETURNS JSONB LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE WHEN jsonb_typeof(p_list) = 'array' THEN p_list ELSE '[]' END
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
    FROM category_tag t LEFT JOIN stage_config c ON c.tag_id = t.id
    WHERE t.id = p_stage AND t.tenant_id = main
      AND t.id <> '0193a5a0-0000-7000-8000-000000000001'
      AND (c.tag_id IS NULL OR c.machine_name NOT LIKE 'undo\_%');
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
            shared.changed, free_stage_slug(p_site, shared.slug), p_site);
    INSERT INTO stage_config (tag_id, machine_name, visibility, is_default)
    SELECT own, 's_' || replace(own::text, '-', ''),
           CASE shared.visibility WHEN 'public' THEN 'internal' ELSE shared.visibility END, FALSE
    WHERE shared.machine_name IS NOT NULL;
    INSERT INTO site_stage (tag_id, tenant_id, local_name, is_default, copied_from)
    VALUES (own, p_site, copied_stage_name(own, shared.machine_name),
            COALESCE(shared.is_default, FALSE)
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
    -- An address something else still has on the network's stage is taken, as it is without
    -- the upgrade: the copy takes that row later.
    IF EXISTS (SELECT 1 FROM url_alias a
               WHERE a.tenant_id = NEW.tenant_id AND a.stage_id = NEW.stage_id
                 AND a.alias = NEW.alias AND a.language = NEW.language
                 AND a.source <> NEW.source AND a.id <> NEW.id) THEN
        RAISE EXCEPTION 'the address % (%) is taken in that stage', NEW.alias, NEW.language
            USING ERRCODE = 'unique_violation', CONSTRAINT = 'uq_url_alias_tenant_alias_lang_stage',
                  TABLE = 'url_alias';
    END IF;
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

--
-- A version is its item's: one that an earlier release stored without a site says the main
-- site, whichever its item's is.
CREATE FUNCTION version_stage_of_its_own_site() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    site CONSTANT UUID := COALESCE((SELECT tenant_id FROM item WHERE id = NEW.item_id), NEW.tenant_id);
BEGIN
    IF NOT stage_is_open_to(NEW.stage_id, site) THEN
        PERFORM site_stage_for(site, NEW.stage_id, TG_TABLE_NAME);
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
        FROM jsonb_array_elements(json_list(p_undo)) u
        UNION ALL
        -- What goes with a deleted item.
        SELECT stage_entity_uuid(r->>'id'), stage_entity_uuid(r->>'tenant_id')
        FROM jsonb_path_query(p_undo, '$[*].before.aliases[*]') r
        UNION ALL
        SELECT stage_entity_uuid(r->>'id'), stage_entity_uuid(r->>'tenant_id')
        FROM jsonb_path_query(p_undo, '$[*].before.menu_links[*]') r
        UNION ALL
        SELECT stage_entity_uuid(e->>'key'), stage_publish_entry_site(e->>'key', NULL)
        FROM jsonb_array_elements(json_list(p_groups)) g, jsonb_array_elements(json_list(g->'entries')) e
        UNION ALL
        SELECT stage_entity_uuid(i->>'item_id'), stage_publish_entry_site(i->>'item_id', NULL)
        FROM jsonb_array_elements(json_list(p_items)) i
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
    UNION SELECT r.stage_id, i.tenant_id FROM item_revision r JOIN item i ON i.id = r.item_id
          WHERE r.stage_id IS NOT NULL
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
    UNION SELECT s.id, t.id FROM editorial_stages() AS s(id) CROSS JOIN tenant t
)
SELECT gen_random_uuid() AS id, h.stage_id, h.tenant_id
FROM held h
JOIN category_tag g ON g.id = h.stage_id
JOIN tenant t ON t.id = h.tenant_id
WHERE h.stage_id <> '0193a5a0-0000-7000-8000-000000000001'
  AND h.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
  -- A tag without a stage's settings that is the site's already stays what it is.
  AND g.tenant_id = '0193a5a0-0001-7000-8000-000000000001';

INSERT INTO category (tenant_id, id, label, description, hierarchy, weight, tag_type)
SELECT DISTINCT w.tenant_id, c.id, c.label, c.description, c.hierarchy, c.weight, c.tag_type
FROM stage_wanted w
JOIN category c ON c.id = 'stages' AND c.tenant_id = '0193a5a0-0001-7000-8000-000000000001'
ON CONFLICT DO NOTHING;

INSERT INTO category_tag (id, category_id, label, description, weight, created, changed, slug, tenant_id)
SELECT w.id, 'stages', t.label, t.description, t.weight, t.created, t.changed,
       free_stage_slug(w.tenant_id, t.slug), w.tenant_id
FROM stage_wanted w JOIN category_tag t ON t.id = w.stage_id;

INSERT INTO stage_config (tag_id, machine_name, visibility, is_default)
SELECT w.id, 's_' || replace(w.id::text, '-', ''),
       -- One stage of the install is public, and that is Live or what was made so by hand.
       CASE c.visibility WHEN 'public' THEN 'internal' ELSE c.visibility END, FALSE
FROM stage_wanted w JOIN stage_config c ON c.tag_id = w.stage_id;

INSERT INTO site_stage (tag_id, tenant_id, local_name, is_default, copied_from)
SELECT w.id, w.tenant_id, copied_stage_name(w.id, c.machine_name),
       COALESCE(c.is_default, FALSE), w.stage_id
FROM stage_wanted w LEFT JOIN stage_config c ON c.tag_id = w.stage_id;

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
       AND EXISTS (SELECT 1 FROM site_stage s JOIN item i ON i.tenant_id = s.tenant_id
                   WHERE s.tag_id = NEW.stage_id AND s.copied_from = OLD.stage_id
                     AND i.id = NEW.item_id)
    THEN
        RETURN NEW;
    END IF;

    RAISE EXCEPTION 'item_revision rows are immutable: the only permitted update is reattributing author_id when the author''s account is deleted';
END;
$$;

-- The claim on an address and the rule on a menu link's parent, as they were
-- (20270102015808, 20270102131531) but for a row whose stage became its site's copy. Two
-- pages of a site at one address, one of them staged, were stored before the claims, and a
-- link under one of another stage before that rule. Both stay as they are until somebody
-- changes them, and the move does not ask.
CREATE OR REPLACE FUNCTION url_alias_claim() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    holder UUID;
    released INTEGER;
BEGIN
    -- A row that says the same address for the same item, in the same stage or in the copy
    -- its site has of it, holds what it held: nothing is claimed, and nothing let go.
    IF TG_OP = 'UPDATE' THEN
        IF (NEW.tenant_id, NEW.source, NEW.alias, NEW.language, NEW.item_id)
               IS NOT DISTINCT FROM (OLD.tenant_id, OLD.source, OLD.alias, OLD.language, OLD.item_id)
           AND (NEW.stage_id = OLD.stage_id OR stage_became_its_copy(OLD.stage_id, NEW.stage_id)) THEN
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP IN ('INSERT', 'UPDATE') THEN
        IF NEW.item_id IS NOT NULL THEN
            FOR attempt IN 1..3 LOOP
                INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id)
                VALUES (NEW.tenant_id, '*', 'alias:' || NEW.language, 'v:' || NEW.alias,
                        NEW.item_id, NULLIF(NEW.stage_id, live))
                ON CONFLICT DO NOTHING;
                -- Held shared until commit: a release of the key waits until
                -- this row is visible before it decides the key is unheld.
                SELECT u.item_id INTO holder FROM item_unique u
                WHERE u.tenant_id = NEW.tenant_id AND u.item_type = '*'
                  AND u.field = 'alias:' || NEW.language AND u.value_key = 'v:' || NEW.alias
                FOR SHARE;
                EXIT WHEN holder IS NOT NULL;
            END LOOP;
            IF holder IS DISTINCT FROM NEW.item_id THEN
                RAISE EXCEPTION 'the address % (%) is another item''s', NEW.alias, NEW.language
                    USING ERRCODE = 'unique_violation', CONSTRAINT = 'url_alias_claimed';
            END IF;
            -- An address the item holds on Live is Live's claim.
            IF NEW.stage_id = live THEN
                UPDATE item_unique u SET stage_id = NULL
                WHERE u.tenant_id = NEW.tenant_id AND u.item_type = '*'
                  AND u.field = 'alias:' || NEW.language AND u.value_key = 'v:' || NEW.alias
                  AND u.stage_id IS NOT NULL;
            END IF;
        ELSIF (TG_OP = 'INSERT' OR OLD.alias IS DISTINCT FROM NEW.alias
               OR OLD.language IS DISTINCT FROM NEW.language
               OR OLD.item_id IS NOT NULL)
              AND EXISTS (SELECT 1 FROM item_unique u
                          WHERE u.tenant_id = NEW.tenant_id AND u.item_type = '*'
                            AND u.field = 'alias:' || NEW.language
                            AND u.value_key = 'v:' || NEW.alias) THEN
            RAISE EXCEPTION 'the address % (%) is an item''s', NEW.alias, NEW.language
                USING ERRCODE = 'unique_violation', CONSTRAINT = 'url_alias_claimed';
        END IF;
    END IF;
    IF TG_OP IN ('UPDATE', 'DELETE') AND OLD.item_id IS NOT NULL THEN
        -- The key first, so a write that claims it (and holds it shared)
        -- has committed before the check below, which reads a snapshot of
        -- its own and so sees that write's row.
        PERFORM 1 FROM item_unique u
        WHERE u.tenant_id = OLD.tenant_id AND u.item_type = '*'
          AND u.field = 'alias:' || OLD.language AND u.value_key = 'v:' || OLD.alias
          AND u.item_id = OLD.item_id
        FOR UPDATE;
        DELETE FROM item_unique u
        WHERE u.tenant_id = OLD.tenant_id AND u.item_type = '*'
          AND u.field = 'alias:' || OLD.language AND u.value_key = 'v:' || OLD.alias
          AND u.item_id = OLD.item_id
          AND NOT EXISTS (SELECT 1 FROM url_alias a
                          WHERE a.item_id = OLD.item_id AND a.language = OLD.language
                            AND a.alias = OLD.alias AND a.tenant_id = OLD.tenant_id);
        GET DIAGNOSTICS released = ROW_COUNT;
        -- Another item's row the upgrade left at the address without its
        -- claim (a stage's, where Live held it) takes the claim over, Live's
        -- first, then the oldest: the address stays held.
        IF released > 0 THEN
            INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id)
            SELECT a.tenant_id, '*', 'alias:' || a.language, 'v:' || a.alias, a.item_id,
                   NULLIF(a.stage_id, live)
            FROM url_alias a
            WHERE a.tenant_id = OLD.tenant_id AND a.alias = OLD.alias
              AND a.language = OLD.language AND a.item_id IS NOT NULL
              AND a.item_id <> OLD.item_id
            ORDER BY (a.stage_id = live) DESC, a.created, a.id
            LIMIT 1
            ON CONFLICT DO NOTHING;
        END IF;
    END IF;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION menu_link_stage_rule() RETURNS TRIGGER AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    above UUID;
    link RECORD;
    parent_stage UUID;
BEGIN
    above := menu_link_above(NEW.fields);
    IF TG_OP = 'UPDATE' THEN
        IF above IS NOT DISTINCT FROM menu_link_above(OLD.fields) AND NEW.tenant_id = OLD.tenant_id
           AND (NEW.stage_id = OLD.stage_id OR stage_became_its_copy(OLD.stage_id, NEW.stage_id)) THEN
            RETURN NULL;
        END IF;
    ELSIF above IS NULL THEN
        RETURN NULL;
    END IF;
    -- At the top level and on Live, which any link may hang under.
    IF above IS NULL AND NEW.stage_id = live THEN
        RETURN NULL;
    END IF;

    IF current_setting('transaction_isolation') NOT IN ('read committed', 'read uncommitted') THEN
        RAISE EXCEPTION 'menu link % needs a read committed transaction: its parent cannot be checked in a % one', NEW.id, current_setting('transaction_isolation')
            USING ERRCODE = 'feature_not_supported', TABLE = 'item';
    END IF;

    PERFORM pg_advisory_xact_lock(hashtext('menu_link_parent_rule'));

    -- The row as the transaction leaves it: a later statement may have changed
    -- or deleted it.
    SELECT i.id, i.tenant_id, i.stage_id, menu_link_above(i.fields) AS above INTO link
    FROM item i WHERE i.id = NEW.id AND i.kind = 7;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF link.above IS NOT NULL THEN
        SELECT p.stage_id INTO parent_stage FROM item p WHERE p.id = link.above AND p.kind = 7;
        IF parent_stage <> live AND parent_stage <> link.stage_id THEN
            RAISE EXCEPTION 'the parent of menu link % is on another stage: a parent must be on Live or on the link''s own stage', link.id
                USING ERRCODE = 'check_violation', CONSTRAINT = 'menu_link_parent_stage', TABLE = 'item';
        END IF;
    END IF;
    IF link.stage_id <> live THEN
        PERFORM 1 FROM item c
        WHERE c.tenant_id = link.tenant_id AND c.kind = 7 AND c.stage_id <> link.stage_id
          AND menu_link_above(c.fields) = link.id;
        IF FOUND THEN
            RAISE EXCEPTION 'menu link % has links under it on another stage: a parent must be on Live or on the link''s own stage', link.id
                USING ERRCODE = 'check_violation', CONSTRAINT = 'menu_link_parent_stage', TABLE = 'item';
        END IF;
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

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
    -- A row that names another site than its item goes to that site's copy, with the rest.
    site CONSTANT UUID := (SELECT tenant_id FROM site_stage WHERE tag_id = p_own);
BEGIN
    SELECT p_ids || COALESCE(array_agg(id), '{}') INTO ids FROM (
        SELECT id FROM item WHERE kind = 8 AND host_id = ANY (p_ids) ORDER BY id FOR UPDATE) t;
    UPDATE item SET stage_id = p_own WHERE id = ANY (ids) AND stage_id = p_shared;

    DELETE FROM item_reference s USING item_reference o
    WHERE s.source_id = ANY (ids) AND s.stage_id = p_shared AND o.stage_id = p_own
      AND s.tenant_id = site
      AND o.source_id = s.source_id AND o.target_id = s.target_id AND o.field = s.field;
    UPDATE item_reference SET stage_id = p_own
    WHERE source_id = ANY (ids) AND stage_id = p_shared AND tenant_id = site;
    UPDATE item_unique SET stage_id = p_own
    WHERE item_id = ANY (ids) AND stage_id = p_shared AND tenant_id = site;
    SELECT array_agg(d.entity_type), array_agg(d.entity_id) INTO types, gone
    FROM url_alias a JOIN stage_deletion d ON d.entity_type = 'url_alias' AND d.entity_id = a.id::text
    WHERE a.item_id = ANY (ids) AND a.tenant_id = site AND d.stage_id = p_shared;
    IF gone IS NOT NULL THEN
        CALL stage_deletions_move(p_shared, p_own, types, gone);
    END IF;
    SELECT array_agg(id) INTO aliases FROM url_alias
    WHERE item_id = ANY (ids) AND tenant_id = site AND stage_id = p_shared;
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

-- Sleeps longer with each of `p_waits` tries in a row, up to 3 seconds, and says every half
-- minute what the move waits for. Returns when it last said so.
CREATE FUNCTION stage_move_waits(p_waits INT, p_since TIMESTAMPTZ, p_told TIMESTAMPTZ, p_what TEXT)
RETURNS TIMESTAMPTZ LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_sleep(LEAST(0.05 * 2 ^ LEAST(p_waits - 1, 6), 3));
    IF clock_timestamp() - p_since > interval '5 seconds'
       AND clock_timestamp() - GREATEST(p_told, p_since - interval '30 seconds') > interval '30 seconds' THEN
        RAISE WARNING 'the upgrade has waited % s for %, held by %. It goes on as soon as that ends. Nothing is lost by stopping the upgrade and starting it again',
            round(extract(epoch FROM clock_timestamp() - p_since)), p_what, stage_processes(
            (SELECT array_agg(DISTINCT l.pid) FROM pg_locks l
             WHERE l.locktype = 'relation' AND l.granted AND l.pid <> pg_backend_pid()
               AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
               AND l.relation = ANY (ARRAY['item', 'item_revision', 'item_reference', 'item_unique',
                       'url_alias', 'stage_item_revision', 'stage_deletion', 'file_managed', 'menu',
                       'config_stage_association', 'stage_retired_copy_translation']::regclass[])
               AND l.mode <> 'AccessShareLock'));
        RETURN clock_timestamp();
    END IF;
    RETURN p_told;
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
    -- How often in a row somebody was in the way, since when, and when that was said.
    waits INT := 0;
    since TIMESTAMPTZ;
    told TIMESTAMPTZ;
    before CONSTANT TEXT := current_setting('lock_timeout');
BEGIN
    PERFORM set_config('lock_timeout', '500ms', false);
    FOR c IN SELECT tag_id AS own, copied_from AS shared, tenant_id AS site FROM site_stage
             WHERE copied_from IS NOT NULL ORDER BY tenant_id, copied_from LOOP
        FOREACH step IN ARRAY ARRAY['items', 'links', 'changes', 'rest'] LOOP
            LOOP
                BEGIN
                    ids := NULL;
                    moved := 0;
                    IF waits >= 5 AND step IN ('items', 'changes') THEN
                        -- Saves of one item that follow each other always hold it: this one
                        -- waits for its turn, with nothing else in its hands.
                        PERFORM set_config('lock_timeout', '2s', false);
                        SELECT array_agg(id) INTO ids FROM (
                            SELECT o.id FROM item o WHERE (step <> 'items' OR o.stage_id = c.shared) AND o.id = (
                                SELECT i.id FROM item i
                                WHERE step = 'items' AND i.stage_id = c.shared AND i.tenant_id = c.site
                                  AND i.kind NOT IN (7, 8)
                                UNION ALL
                                SELECT i.id FROM stage_item_revision p JOIN item i ON i.id = p.item_id
                                WHERE step = 'changes' AND p.stage_id = c.shared AND i.tenant_id = c.site
                                LIMIT 1) FOR UPDATE) i;
                        PERFORM set_config('lock_timeout', '500ms', false);
                    END IF;
                    IF ids IS NOT NULL THEN
                        NULL;
                    ELSIF step = 'items' THEN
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
                    END IF;
                    -- Somebody holds what is left.
                    waits := CASE WHEN ids IS NULL AND moved > 0 THEN waits + 1 ELSE 0 END;
                    again := 0;
                EXCEPTION
                    WHEN lock_not_available OR deadlock_detected THEN
                        moved := 1;
                        waits := waits + 1;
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
                -- Asks less and less often, so that no save is kept waiting again and again.
                IF waits = 0 THEN
                    since := NULL;
                ELSE
                    since := COALESCE(since, clock_timestamp());
                    told := stage_move_waits(waits, since, told,
                        format('what site %s has in stage %s (%s)', c.site, c.shared, step));
                END IF;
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
                waits := 0;
            EXCEPTION WHEN lock_not_available OR deadlock_detected THEN
                moved := 1;
                waits := waits + 1;
            END;
            COMMIT;
            EXIT WHEN moved = 0;
            since := CASE WHEN waits = 1 THEN clock_timestamp() ELSE since END;
            told := stage_move_waits(waits, since, told,
                format('the %s of content on Live in the stages', step));
        END LOOP;
    END LOOP;

    -- The versions a stage published long ago have no index on their stage: they are
    -- listed once. Nobody else changes a version.
    DROP TABLE IF EXISTS stage_versions;
    CREATE TEMPORARY TABLE stage_versions AS
        SELECT r.id, s.tag_id AS own, row_number() OVER () AS n FROM item_revision r
        JOIN item i ON i.id = r.item_id
        JOIN site_stage s ON s.copied_from = r.stage_id AND s.tenant_id = i.tenant_id;
    COMMIT;
    CREATE INDEX ON stage_versions (n);
    moved := 0;
    WHILE moved < COALESCE((SELECT max(n) FROM stage_versions), 0) LOOP
        BEGIN
            UPDATE item_revision r SET stage_id = v.own FROM stage_versions v
            WHERE v.n > moved AND v.n <= moved + p_batch AND r.id = v.id;
            moved := moved + p_batch;
            waits := 0;
        EXCEPTION WHEN lock_not_available OR deadlock_detected THEN
            waits := waits + 1;
        END;
        COMMIT;
        IF waits > 0 THEN
            since := CASE WHEN waits = 1 THEN clock_timestamp() ELSE since END;
            told := stage_move_waits(waits, since, told, 'versions of content');
        END IF;
    END LOOP;
    DROP TABLE stage_versions;
    PERFORM set_config('lock_timeout', before, false);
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
