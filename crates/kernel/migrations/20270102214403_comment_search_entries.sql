-- Each comment has its own search entry, 3 of 9: who writes it.
--
-- Until now a write of a comment built its host's search vector again over the
-- whole thread. From here on a comment item has a vector of its own, written by
-- the database whoever writes the row, and empty unless a visitor of the host sees
-- the comment: published, with every comment above it there and published.
--
-- The nine files are applied while the release before serves and posts comments,
-- in the order that leaves no comment without a way to be found:
--
--   3. This file: every comment written from now on has its entry. The host's
--      vector goes on holding the words of its thread, for the release before.
--   4. The entries of the comments that are there, in batches.
--   5. Their index.
--   6. The host's vector stops holding its thread, and a comment's write stops
--      touching it. This release searches the entries; the one before finds a host
--      by its comments until file 7 reaches it.
--   7. The vectors of the hosts without the words of their threads, in batches.
--   8. The index of the hosts' words is made small again.
--   9. What only the move needed goes.

-- ---------------------------------------------------------------------------
-- What an entry holds
-- ---------------------------------------------------------------------------

-- The words of one comment that everybody who may read the comment is shown, all at
-- weight D: its subject, its text, and the text its type's own fields hold.
--
-- Left out: a field limited to some roles; a link to an item, which is shown only to
-- those who may open the item; a value under a name its type has no field for; and
-- everything of an erased comment. `p_hidden` leaves out more fields, those a plugin
-- hides from one viewer (`crates/kernel/src/search/entries.rs`).
--
-- A comment too long for a vector keeps the words it begins with: what does not fit is
-- halved until it does, and its write never fails for it.
--
-- Its query keeps one plan: planned for every comment, as the database
-- would choose, six sevenths of the time went into plans.
CREATE FUNCTION comment_entry_words(p_tenant UUID, p_type TEXT, p_title TEXT, p_fields JSONB,
                                    p_hidden TEXT[] DEFAULT '{}')
RETURNS tsvector
LANGUAGE plpgsql STABLE SET enable_seqscan TO 'off'
    SET plan_cache_mode TO 'force_generic_plan' AS $$
DECLARE
    vector tsvector := ''::tsvector;
    part TEXT;
BEGIN
    IF p_fields->'tombstone' = 'true'::jsonb THEN
        RETURN vector;
    END IF;
    FOR part IN
        WITH defined AS (
            SELECT def->>'field_name' AS name,
                   CASE
                       WHEN def->'field_type' = '"TextLong"'::jsonb THEN 'text'
                       WHEN jsonb_typeof(def->'field_type') = 'object'
                            AND def->'field_type' ? 'Text' THEN 'text'
                       WHEN def->'field_type' = '"Link"'::jsonb
                            OR (jsonb_typeof(def->'field_type') = 'object'
                                AND def->'field_type' ? 'Link') THEN 'link'
                       WHEN def->'field_type' = '"List"'::jsonb THEN 'list'
                   END AS reads,
                   def->'settings'->'allowed_values' AS allowed_values,
                   -- The limit the kernel reads (field_limits.rs), and a field only
                   -- the kernel writes.
                   COALESCE(def->'settings'->'access'->'view' = 'true'::jsonb
                            OR def->'settings'->'system' = 'true'::jsonb, FALSE) AS kept_back,
                   n
            FROM item_type_of(p_tenant, p_type) t,
                 jsonb_array_elements(
                     CASE WHEN jsonb_typeof(t.settings->'fields') = 'array'
                          THEN t.settings->'fields' ELSE '[]'::jsonb END
                 ) WITH ORDINALITY AS d(def, n)
        ),
        searched AS (
            -- The text is every comment's, whatever its type says of it.
            SELECT 'body' AS name, 'text' AS reads, NULL::jsonb AS allowed_values, 0::bigint AS n
            UNION ALL
            SELECT name, reads, allowed_values, n FROM defined
            WHERE name <> 'body' AND reads IS NOT NULL
        )
        SELECT words FROM (
            SELECT p_title AS words, -1::bigint AS n
            UNION ALL
            SELECT (SELECT string_agg(
                        CASE s.reads
                            WHEN 'text' THEN concat_ws(' ',
                                COALESCE(e.v->>'value',
                                         CASE WHEN jsonb_typeof(e.v) = 'string' THEN e.v #>> '{}' END),
                                e.v->>'summary')
                            WHEN 'link' THEN e.v->>'title'
                            ELSE (SELECT av->>'label'
                                  FROM jsonb_array_elements(
                                      CASE WHEN jsonb_typeof(s.allowed_values) = 'array'
                                           THEN s.allowed_values ELSE '[]'::jsonb END) AS av
                                  WHERE av->>'key' = (e.v #>> '{}') LIMIT 1)
                        END, ' ' ORDER BY e.at)
                    FROM jsonb_array_elements(
                        CASE WHEN jsonb_typeof(p_fields->s.name) = 'array' THEN p_fields->s.name
                             ELSE jsonb_build_array(p_fields->s.name) END) WITH ORDINALITY AS e(v, at)
                    -- In a field of any kind: a link kept from before stays one.
                    WHERE jsonb_typeof(e.v) <> 'object' OR NOT e.v ? 'target_item'),
                   s.n
            FROM searched s
            WHERE p_fields ? s.name
              AND NOT s.name = ANY(p_hidden)
              AND NOT EXISTS (SELECT 1 FROM defined d WHERE d.name = s.name AND d.kept_back)
        ) said
        WHERE words <> ''
        ORDER BY said.n
    LOOP
        part := regexp_replace(part, '<[^>]*>', ' ', 'g');
        vector := vector || to_tsvector('english', part);
    END LOOP;
    RETURN vector;
EXCEPTION WHEN program_limit_exceeded THEN
    WHILE length(part) > 1 LOOP
        -- Up to a space, so that no word is cut.
        part := left(part, length(part) / 2);
        part := COALESCE(substring(part FROM '^(.*)\s'), part);
        BEGIN
            RETURN vector || to_tsvector('english', part);
        EXCEPTION WHEN program_limit_exceeded THEN
            NULL;
        END;
    END LOOP;
    RETURN vector;
END;
$$;

-- Whether a visitor of `p_host` sees the comment at `p_thread`: it is published, and
-- so is every comment above it, whose keys its own key begins with. VOLATILE, so that
-- a trigger sees what its own statement and the ones before it wrote.
--
-- This and what follows read a thread by its key, which only a comment has, and do not
-- say `kind = 1` beside it: of a long thread the planner may then take an index that
-- holds the whole of it in another order.
CREATE FUNCTION comment_is_seen(p_host UUID, p_thread TEXT, p_status SMALLINT) RETURNS BOOLEAN
LANGUAGE plpgsql VOLATILE SET enable_seqscan TO 'off' AS $$
DECLARE
    key TEXT COLLATE "C" := p_thread;
BEGIN
    IF p_host IS NULL OR p_thread IS NULL OR p_status IS DISTINCT FROM 1 THEN
        RETURN FALSE;
    END IF;
    WHILE strpos(key, '.') > 0 LOOP
        key := left(key, length(key) - strpos(reverse(key), '.'));
        PERFORM 1 FROM item WHERE host_id = p_host AND thread = key AND status = 1;
        IF NOT FOUND THEN
            RETURN FALSE;
        END IF;
    END LOOP;
    RETURN TRUE;
END;
$$;

-- A comment's entry is written by what its type says, so a write of one holds the type
-- as it is until it ends: a change of the type waits for it, before it touches a row
-- (`ItemType::wait_for_comments`), and holds off the next. A lock of its own and not
-- the type's row: one that a site is only now given holds no comment back.
CREATE FUNCTION comment_type_held() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(
        hashtextextended('comment_type:' || NEW.tenant_id || ':' || NEW.type, 0));
    RETURN NEW;
END;
$$;
-- The first of the triggers by its name, and so before `item_type_known` holds a row of
-- the type. Only a comment has both a host and a thread; its kind is not set yet.
CREATE TRIGGER comment_type_held
    BEFORE INSERT OR UPDATE OF title, fields, type, tenant_id, status, host_id, thread, search_vector
    ON item FOR EACH ROW WHEN (NEW.host_id IS NOT NULL AND NEW.thread IS NOT NULL)
    EXECUTE FUNCTION comment_type_held();

-- The entry is the database's alone: whatever a statement writes into it, this
-- writes what it is. To have one made again, write anything.
CREATE FUNCTION comment_entry_write() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.search_vector := CASE
        WHEN comment_is_seen(NEW.host_id, NEW.thread, NEW.status)
        THEN comment_entry_words(NEW.tenant_id, NEW.type, NEW.title, NEW.fields)
        ELSE ''::tsvector END;
    RETURN NEW;
END;
$$;
-- After `item_set_kind` and `trg_item_search`, by its name.
CREATE TRIGGER trg_item_search_comment
    BEFORE INSERT OR UPDATE OF title, fields, type, tenant_id, status, host_id, thread, search_vector
    ON item FOR EACH ROW WHEN (NEW.kind = 1) EXECUTE FUNCTION comment_entry_write();

-- ---------------------------------------------------------------------------
-- The replies to a comment that is hidden, shown or gone
-- ---------------------------------------------------------------------------

-- The replies whose entries wait to be made again, because there are too many for the
-- write that hid or showed the comment above them: every comment of `host_id` under
-- `thread`. No search finds one of them while the row is here, so hiding a comment
-- hides them at once. `after`: made again up to this key.
CREATE TABLE comment_search_pending (
    host_id UUID NOT NULL REFERENCES item (id) ON DELETE CASCADE,
    thread TEXT COLLATE "C" NOT NULL,
    after TEXT COLLATE "C" NOT NULL,
    queued TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (host_id, thread)
);

-- Make the entries of `p_comments` again, those that are published, taken in the order
-- of their threads.
CREATE FUNCTION comment_entries_again(p_comments UUID[]) RETURNS VOID
LANGUAGE plpgsql SET enable_seqscan TO 'off' SET enable_nestloop TO 'on' AS $$
BEGIN
    UPDATE item SET search_vector = ''::tsvector WHERE id IN (
        SELECT id FROM item WHERE id = ANY(p_comments) AND kind = 1 AND status = 1
        ORDER BY host_id, thread FOR NO KEY UPDATE);
END;
$$;

-- Make the entries under `p_thread` again: up to 10,000 now, more by cron
-- (`comment_entries_catch_up`). Every published one is written, whatever this
-- transaction sees in it: another may be writing it at the same time, and waits.
CREATE FUNCTION comment_entries_below(p_host UUID, p_thread TEXT) RETURNS VOID
LANGUAGE plpgsql SET enable_seqscan TO 'off' SET enable_nestloop TO 'on' AS $$
DECLARE
    below BIGINT;
BEGIN
    SELECT count(*) INTO below FROM (
        SELECT 1 FROM item WHERE host_id = p_host
        AND thread > p_thread AND thread < p_thread || '/' ORDER BY thread LIMIT 10001) b;
    IF below > 10000 THEN
        INSERT INTO comment_search_pending (host_id, thread, after)
        VALUES (p_host, p_thread, p_thread)
        ON CONFLICT (host_id, thread) DO UPDATE SET after = EXCLUDED.after, queued = EXCLUDED.queued;
    ELSIF below > 0 THEN
        UPDATE item SET search_vector = ''::tsvector WHERE id IN (
            SELECT id FROM item WHERE host_id = p_host AND status = 1
            AND thread > p_thread AND thread < p_thread || '/'
            ORDER BY thread FOR NO KEY UPDATE);
    END IF;
END;
$$;

-- Make the next `batch` entries that wait. How many comments it went through, or NULL
-- when none wait, or another server is at it.
--
-- What waits is read and not locked: a write may hold a reply this waits for, and go on
-- to hide a comment above it. If it did, `queued` is another and all of them wait again,
-- for the next run.
CREATE FUNCTION comment_entries_catch_up(batch INT) RETURNS BIGINT
LANGUAGE plpgsql SET enable_seqscan TO 'off' AS $$
DECLARE
    job comment_search_pending;
    past TEXT COLLATE "C";
    done BIGINT;
BEGIN
    IF NOT pg_try_advisory_xact_lock(hashtextextended('comment_search_pending', 0)) THEN
        RETURN NULL;
    END IF;
    SELECT * INTO job FROM comment_search_pending ORDER BY queued, host_id, thread LIMIT 1;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    SELECT max(b.thread), count(*) INTO past, done FROM (
        SELECT thread FROM item
        WHERE host_id = job.host_id AND thread > job.after AND thread < job.thread || '/'
        ORDER BY thread LIMIT batch) b;
    UPDATE item SET search_vector = ''::tsvector WHERE id IN (
        SELECT id FROM item WHERE host_id = job.host_id AND status = 1
        AND thread > job.after AND thread <= past
        ORDER BY thread FOR NO KEY UPDATE);
    PERFORM 1 FROM comment_search_pending
    WHERE host_id = job.host_id AND thread = job.thread AND queued = job.queued
    FOR UPDATE SKIP LOCKED;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF done < batch THEN
        DELETE FROM comment_search_pending WHERE host_id = job.host_id AND thread = job.thread;
    ELSE
        UPDATE comment_search_pending SET after = past
        WHERE host_id = job.host_id AND thread = job.thread;
    END IF;
    RETURN done;
END;
$$;

-- ---------------------------------------------------------------------------
-- The comments of a type that says something else of a field
-- ---------------------------------------------------------------------------

-- The fields of a site's comment type that entries still hold as the type said before it
-- was changed. The change writes this row and no comment. From then on a search reads a
-- comment that holds a value in one of `names` by what the type says now, until cron has
-- made its entry again. Those up to (`after_host`, `after_thread`) have theirs. `waited`:
-- no write is left that read the type as it was.
CREATE TABLE comment_search_fields (
    tenant_id UUID NOT NULL REFERENCES tenant (id) ON DELETE CASCADE,
    type TEXT NOT NULL,
    names TEXT[] NOT NULL,
    after_host UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    after_thread TEXT COLLATE "C" NOT NULL DEFAULT '',
    waited BOOLEAN NOT NULL DEFAULT FALSE,
    queued TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, type)
);

-- What the entries of a comment type's comments read of each field of its `settings`.
CREATE FUNCTION comment_fields_read(p_settings JSONB) RETURNS TABLE (name TEXT, reads JSONB)
LANGUAGE sql IMMUTABLE AS $$
    SELECT DISTINCT ON (1) def->>'field_name',
           jsonb_build_array(def->'field_type', def #> '{settings,allowed_values}',
                             def #> '{settings,access,view}', def #> '{settings,system}')
    FROM jsonb_array_elements(CASE WHEN jsonb_typeof(p_settings->'fields') = 'array'
                                   THEN p_settings->'fields' ELSE '[]'::jsonb END)
         WITH ORDINALITY AS d(def, n)
    WHERE def->>'field_name' IS NOT NULL
    ORDER BY 1, n DESC;
$$;

-- Note the fields that an entry reads another way by the settings `p_after` of a site's
-- comment type than by `p_before`: one that is there in one of them alone, of another
-- kind, with other labels or another limit. NULL is no type, which has no comments.
CREATE FUNCTION comment_type_says(p_site UUID, p_type TEXT, p_before JSONB, p_after JSONB)
RETURNS VOID
LANGUAGE plpgsql SET enable_seqscan TO 'off' AS $$
DECLARE
    changed TEXT[];
BEGIN
    IF p_before IS NULL OR p_after IS NULL THEN
        RETURN;
    END IF;
    changed := ARRAY(SELECT name FROM comment_fields_read(p_before) b
                     FULL JOIN comment_fields_read(p_after) a USING (name)
                     WHERE b.reads IS DISTINCT FROM a.reads ORDER BY name);
    IF changed = '{}' THEN
        RETURN;
    END IF;
    -- A change before this one may wait still: its fields begin again with these. A site
    -- that is being deleted takes its types with it.
    INSERT INTO comment_search_fields AS f (tenant_id, type, names)
    SELECT p_site, p_type, changed
    WHERE EXISTS (SELECT 1 FROM tenant WHERE id = p_site)
      AND EXISTS (SELECT 1 FROM item WHERE kind = 1 AND tenant_id = p_site AND type = p_type)
    ON CONFLICT (tenant_id, type) DO UPDATE
    SET names = ARRAY(SELECT DISTINCT unnest(f.names || EXCLUDED.names)),
        after_host = EXCLUDED.after_host, after_thread = EXCLUDED.after_thread,
        waited = EXCLUDED.waited, queued = EXCLUDED.queued;
END;
$$;

-- The database notes it, whoever changes the type: a server of the release before does
-- not know that it has to. A site reads its own row of the type, and where it has none
-- the shared one, which is a template for the main site alone (`item_type_of`).
CREATE FUNCTION comment_type_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    main CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    before_it JSONB;
    after_it JSONB;
    shared JSONB;
    site UUID;
BEGIN
    IF TG_TABLE_NAME = 'site_item_type' THEN
        site := CASE WHEN TG_OP = 'DELETE' THEN OLD.tenant_id ELSE NEW.tenant_id END;
        IF TG_OP <> 'UPDATE' THEN
            SELECT COALESCE(c.settings, '{}'::jsonb) INTO shared FROM item_type c
            WHERE c.type = CASE WHEN TG_OP = 'DELETE' THEN OLD.type ELSE NEW.type END
              AND (NOT c.template OR site = main);
        END IF;
        before_it := CASE WHEN TG_OP = 'INSERT' THEN shared
                          ELSE COALESCE(OLD.settings, '{}'::jsonb) END;
        after_it := CASE WHEN TG_OP = 'DELETE' THEN shared
                         ELSE COALESCE(NEW.settings, '{}'::jsonb) END;
        PERFORM comment_type_says(
            site, CASE WHEN TG_OP = 'DELETE' THEN OLD.type ELSE NEW.type END, before_it, after_it);
        RETURN NULL;
    END IF;
    FOR site IN SELECT t.id FROM tenant t
                WHERE (t.id = main OR NOT (OLD.template OR NEW.template))
                  AND NOT EXISTS (SELECT 1 FROM site_item_type o
                                  WHERE o.tenant_id = t.id AND o.type = NEW.type)
                ORDER BY t.id
    LOOP
        PERFORM comment_type_says(site, NEW.type, COALESCE(OLD.settings, '{}'::jsonb),
                                  COALESCE(NEW.settings, '{}'::jsonb));
    END LOOP;
    RETURN NULL;
END;
$$;
CREATE TRIGGER comment_type_changed AFTER INSERT ON site_item_type
    FOR EACH ROW WHEN (NEW.kind = 'comment') EXECUTE FUNCTION comment_type_changed();
CREATE TRIGGER comment_type_changed_update AFTER UPDATE OF settings ON site_item_type
    FOR EACH ROW WHEN (NEW.kind = 'comment' AND OLD.settings IS DISTINCT FROM NEW.settings)
    EXECUTE FUNCTION comment_type_changed();
CREATE TRIGGER comment_type_changed_delete AFTER DELETE ON site_item_type
    FOR EACH ROW WHEN (OLD.kind = 'comment') EXECUTE FUNCTION comment_type_changed();
CREATE TRIGGER comment_type_changed_update AFTER UPDATE OF settings ON item_type
    FOR EACH ROW WHEN (NEW.kind = 'comment' AND OLD.settings IS DISTINCT FROM NEW.settings)
    EXECUTE FUNCTION comment_type_changed();

-- Go on with the type that waits longest: through the next `batch` comments, of any
-- type, in the order of their threads, which has an index. How many it went through, or
-- NULL when none waits, or another server is at it, or the type was changed again
-- meanwhile, which begins it again at the next run.
--
-- It begins once no write is left that read the type as it was: one that commits after
-- this had passed would keep the words. Each holds the type (`comment_type_held`), so
-- this takes it alone for a moment, in a run of its own. It asks for up to a second and
-- does not stand in line, where every comment posted meanwhile would stand behind it.
--
-- What waits is read and not locked: a change of the type may hold this up, and writes
-- the row.
CREATE FUNCTION comment_entries_of_fields(batch INT) RETURNS BIGINT
LANGUAGE plpgsql SET enable_seqscan TO 'off' AS $$
DECLARE
    job comment_search_fields;
    alone BOOLEAN;
    to_host UUID;
    to_thread TEXT COLLATE "C";
    done BIGINT;
BEGIN
    IF NOT pg_try_advisory_xact_lock(hashtextextended('comment_search_fields', 0)) THEN
        RETURN NULL;
    END IF;
    SELECT * INTO job FROM comment_search_fields ORDER BY queued, tenant_id, type LIMIT 1;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF NOT job.waited THEN
        FOR tries IN 1..20 LOOP
            alone := pg_try_advisory_xact_lock(
                hashtextextended('comment_type:' || job.tenant_id || ':' || job.type, 0));
            EXIT WHEN alone;
            PERFORM pg_sleep(0.05);
        END LOOP;
        PERFORM 1 FROM comment_search_fields
        WHERE tenant_id = job.tenant_id AND type = job.type AND queued = job.queued
        FOR UPDATE SKIP LOCKED;
        IF NOT alone OR NOT FOUND THEN
            RETURN NULL;
        END IF;
        UPDATE comment_search_fields SET waited = TRUE
        WHERE tenant_id = job.tenant_id AND type = job.type;
        RETURN 0;
    END IF;
    WITH next AS MATERIALIZED (
        SELECT host_id, thread FROM item
        WHERE host_id IS NOT NULL AND kind = 1
          AND (host_id, thread) > (job.after_host, job.after_thread)
        ORDER BY host_id, thread LIMIT batch)
    SELECT n.host_id, n.thread, (SELECT count(*) FROM next) INTO to_host, to_thread, done
    FROM next n ORDER BY n.host_id DESC, n.thread DESC LIMIT 1;
    IF to_host IS NOT NULL THEN
        UPDATE item SET search_vector = ''::tsvector WHERE id IN (
            SELECT id FROM item
            WHERE host_id IS NOT NULL AND kind = 1 AND status = 1
              AND tenant_id = job.tenant_id AND type = job.type AND fields ?| job.names
              AND (host_id, thread) > (job.after_host, job.after_thread)
              AND (host_id, thread) <= (to_host, to_thread)
            ORDER BY host_id, thread FOR NO KEY UPDATE);
    END IF;
    PERFORM 1 FROM comment_search_fields
    WHERE tenant_id = job.tenant_id AND type = job.type AND queued = job.queued
    FOR UPDATE SKIP LOCKED;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF COALESCE(done, 0) < batch THEN
        DELETE FROM comment_search_fields WHERE tenant_id = job.tenant_id AND type = job.type;
    ELSE
        UPDATE comment_search_fields SET after_host = to_host, after_thread = to_thread
        WHERE tenant_id = job.tenant_id AND type = job.type;
    END IF;
    RETURN COALESCE(done, 0);
END;
$$;

-- Make the entries under each of the comments at `p_threads` of `p_hosts` again,
-- which a statement hid, showed or deleted. One under another of them is done with it.
--
-- Most comments have no reply: the key that follows one in the thread says so. That key is
-- looked up once for all the comments before it, because a statement that deleted ten
-- thousand of them left as many dead rows to pass.
CREATE FUNCTION comment_entries_follow(p_hosts UUID[], p_threads TEXT[]) RETURNS VOID
LANGUAGE plpgsql SET enable_seqscan TO 'off' SET enable_nestloop TO 'on' AS $$
DECLARE
    -- A host deleted with its comments leaves none behind.
    there UUID[] := ARRAY(SELECT id FROM item WHERE id = ANY(p_hosts));
    c RECORD;
    host UUID;
    top TEXT;
    following TEXT COLLATE "C";
BEGIN
    FOR c IN SELECT DISTINCT u.host_id, u.thread COLLATE "C" AS thread
             FROM unnest(p_hosts, p_threads) AS u(host_id, thread)
             WHERE u.host_id = ANY(there)
             ORDER BY 1, 2
    LOOP
        IF host IS DISTINCT FROM c.host_id THEN
            host := c.host_id;
            top := NULL;
            following := '';
        ELSIF starts_with(c.thread, top || '.') THEN
            CONTINUE;
        END IF;
        -- NULL when the thread ends before.
        IF following <= c.thread THEN
            following := (SELECT r.thread FROM item r WHERE r.host_id = host
                          AND r.thread > c.thread ORDER BY r.thread LIMIT 1);
        END IF;
        IF following < c.thread || '/' THEN
            top := c.thread;
            PERFORM comment_entries_below(host, top);
        END IF;
    END LOOP;
END;
$$;

-- As 20261231185516_incompatible_comments_into_items.sql has them, and the entries of
-- the replies: in the order every write takes the rows, the comments before what is
-- written for their host.
CREATE OR REPLACE FUNCTION comment_items_written() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    hosts UUID[];
    threads TEXT[];
BEGIN
    SELECT array_agg(host_id), array_agg(thread) INTO hosts, threads
    FROM written WHERE kind = 1 AND status = 1;
    IF hosts IS NOT NULL THEN
        PERFORM comment_entries_follow(hosts, threads);
        PERFORM comment_hosts_written(ARRAY(SELECT DISTINCT unnest(hosts)));
    END IF;
    RETURN NULL;
END;
$$;
-- The two sets of rows are joined by a hash whatever the plan was made for: the plan
-- of a statement that changed one row is kept, and the next may change ten thousand.
CREATE OR REPLACE FUNCTION comment_items_changed() RETURNS trigger
LANGUAGE plpgsql SET enable_nestloop TO 'off' AS $$
DECLARE
    moved UUID[];
    hosts UUID[];
    threads TEXT[];
    queued UUID[];
BEGIN
    SELECT array_agg(n.id) FILTER (WHERE n.status = 1
               AND (n.host_id, n.thread) IS DISTINCT FROM (o.host_id, o.thread)),
           array_agg(n.host_id) FILTER (WHERE (n.status = 1) IS DISTINCT FROM (o.status = 1)),
           array_agg(n.thread) FILTER (WHERE (n.status = 1) IS DISTINCT FROM (o.status = 1)),
           array_agg(DISTINCT n.host_id) FILTER (WHERE (n.status = 1 OR o.status = 1)
               AND (n.status, n.title, n.fields, n.thread)
                   IS DISTINCT FROM (o.status, o.title, o.fields, o.thread))
    INTO moved, hosts, threads, queued
    FROM after_write n JOIN before_write o ON o.id = n.id
    WHERE n.kind = 1;
    -- Moved in the thread: what is above each is known once all of them are moved.
    IF moved IS NOT NULL THEN
        PERFORM comment_entries_again(moved);
    END IF;
    IF hosts IS NOT NULL THEN
        PERFORM comment_entries_follow(hosts, threads);
    END IF;
    PERFORM comment_hosts_written(queued);
    RETURN NULL;
END;
$$;

-- ---------------------------------------------------------------------------
-- The comments that are there
-- ---------------------------------------------------------------------------

-- Write the entry of every comment of every site, `batch` comments at a time in the
-- order of the threads, each batch committed on its own. A run that was stopped is run
-- again: it passes over the entries that are there.
CREATE PROCEDURE comment_search_entries(batch INT)
LANGUAGE plpgsql AS $$
DECLARE
    from_host UUID := '00000000-0000-0000-0000-000000000000';
    from_thread TEXT COLLATE "C" := '';
    to_host UUID;
    to_thread TEXT COLLATE "C";
BEGIN
    LOOP
        SELECT b.host_id, b.thread INTO to_host, to_thread FROM (
            SELECT host_id, thread FROM item
            WHERE host_id IS NOT NULL AND kind = 1 AND (host_id, thread) > (from_host, from_thread)
            ORDER BY host_id, thread LIMIT batch
        ) b ORDER BY b.host_id DESC, b.thread DESC LIMIT 1;
        EXIT WHEN to_host IS NULL;
        UPDATE item SET search_vector = ''::tsvector WHERE id IN (
            SELECT id FROM item
            WHERE host_id IS NOT NULL AND kind = 1 AND status = 1
              AND (host_id, thread) > (from_host, from_thread)
              AND (host_id, thread) <= (to_host, to_thread)
              AND COALESCE(search_vector, ''::tsvector) = ''::tsvector
            ORDER BY host_id, thread FOR NO KEY UPDATE);
        COMMIT;
        from_host := to_host;
        from_thread := to_thread;
    END LOOP;
END;
$$;
