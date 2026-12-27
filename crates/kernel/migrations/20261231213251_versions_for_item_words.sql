-- Every item's words have a version, 1 of 2: the rule and the procedure
-- (BG167a).
--
-- A config import used to overwrite an item without a version, unless its
-- type was moderated. Its row then holds words that no version has: the
-- history shows others, the next save loses them, and a stage that holds a
-- change to the item sees no conflict. From this release an import writes a
-- version for every item it creates or changes; the next file gives one to the
-- items that earlier imports left without.
--
-- Additive: the previous release keeps working on this schema, and the site is
-- served while the next file runs.

-- Record the words the rows of `p_items` hold as a version of each, and make
-- it current. Only for an item that has no current version, or whose title or
-- fields are not its current version's: for any other nothing is written, so
-- calling it again adds nothing. The caller holds the rows locked, and gives
-- the id of each version (`p_revisions`, in the order of `p_items`), when it is
-- made (`p_at`) and its log line. Returns how many it wrote.
--
-- Its author is the `system` account of the item's site: nobody recorded who
-- wrote the words. It keeps the moderation state of the version it replaces,
-- which is the state the item was in.
--
-- With `p_always` a version is written whether or not the words have one, in the
-- state `p_state`: a config import's, of an item it created or changed.
--
-- **Where it sorts.** The kernel reads the item's latest version, by date and
-- then by id, as the draft that waits when it is not the current one
-- (`Item::latest_revision`). So:
--   * versions that are ahead of the current one stay ahead: the new one is
--     dated before the first of them, whatever `p_at` is;
--   * it always sorts after the current one, which would otherwise pass for a
--     draft. When that one is dated at or after the date it would get, it
--     takes the same date and an id just above.
-- A version that a stage published counts from when it was published.
CREATE OR REPLACE FUNCTION keep_item_words(
    p_items UUID[], p_revisions UUID[], p_at BIGINT, p_log TEXT,
    p_always BOOLEAN DEFAULT FALSE, p_state TEXT DEFAULT NULL
) RETURNS BIGINT LANGUAGE plpgsql AS $$
DECLARE
    kept BIGINT;
BEGIN
    WITH unkept AS MATERIALIZED (
        SELECT i.id, n.revision, i.author_id, i.title, i.status, i.fields, i.tenant_id,
               i.retention_days,
               CASE WHEN p_always THEN p_state ELSE c.moderation_state END AS moderation_state,
               COALESCE(p.published_at, c.created) AS at, COALESCE(p.publish_order, c.id) AS ord
        FROM unnest(p_items, p_revisions) AS n(item, revision)
        JOIN item i ON i.id = n.item
        LEFT JOIN item_revision c ON c.id = i.current_revision_id
        LEFT JOIN stage_published_revision p ON p.revision_id = c.id
        WHERE p_always OR c.id IS NULL OR c.title IS DISTINCT FROM i.title
           OR c.fields IS DISTINCT FROM i.fields
    ), beside AS (
        SELECT u.*, (
            SELECT min(h.at) FROM (
                SELECT r.created AS at, r.id AS ord FROM item_revision r
                WHERE r.item_id = u.id AND r.stage_id IS NULL
                UNION ALL
                SELECT s.published_at, s.publish_order FROM stage_published_revision s
                WHERE s.item_id = u.id
            ) h WHERE u.at IS NULL OR (h.at, h.ord) > (u.at, u.ord)
        ) AS ahead
        FROM unkept u
    ), placed AS (
        SELECT b.*, COALESCE((d.at, b.revision) <= (b.at, b.ord), FALSE) AS follows, d.at AS dated
        FROM beside b
        CROSS JOIN LATERAL (SELECT LEAST(p_at, b.ahead - 1) AS at) d
    ), made AS (
        INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                                   moderation_state, tenant_id, retention_days)
        SELECT CASE WHEN p.follows
                    -- An id just above it: its last 8 digits, which are random,
                    -- become larger ones. Not simply the next id, because the
                    -- items one publish made current share its `ord`.
                    THEN (left(p.ord::text, 28) || lpad(to_hex(
                        (l.digits + 1 + floor(random() * (4294967295 - l.digits))::bigint)
                        & 4294967295), 8, '0'))::uuid
                    ELSE p.revision END,
               p.id,
               COALESCE((SELECT s.id FROM users s
                         WHERE s.tenant_id = p.tenant_id AND s.service_kind = 'system'),
                        p.author_id),
               p.title, p.status, p.fields,
               CASE WHEN p.follows THEN p.at ELSE p.dated END,
               p_log, p.moderation_state, p.tenant_id, p.retention_days
        FROM placed p
        CROSS JOIN LATERAL (
            SELECT ('x' || right(p.ord::text, 8))::bit(32)::bigint AS digits) l
        RETURNING id, item_id
    )
    UPDATE item i SET current_revision_id = made.id FROM made WHERE i.id = made.item_id;
    GET DIAGNOSTICS kept = ROW_COUNT;
    RETURN kept;
END;
$$;

-- `keep_item_words` for every item of every site, `batch` items at a time,
-- each batch committed on its own. A run that was stopped is run again: what
-- it wrote stays, and it walks past it.
--
-- It stays after the upgrade. An import by a server of the previous release
-- that was still running can leave words without a version again, and
-- `CALL versions_for_item_words(10000);` finds them (UPGRADING.md).
--
-- The rows are locked by a statement of their own, in id order. The next one
-- reads them as they are once the locks are held, so an item saved in between
-- has its version and gets no second one.
CREATE OR REPLACE PROCEDURE versions_for_item_words(batch INT)
LANGUAGE plpgsql AS $$
DECLARE
    after UUID := '00000000-0000-0000-0000-000000000000';
    last UUID;
    items UUID[];
    revisions UUID[];
BEGIN
    LOOP
        SELECT b.id INTO last FROM (
            SELECT i.id FROM item i WHERE i.id > after ORDER BY i.id LIMIT batch
        ) b ORDER BY b.id DESC LIMIT 1;
        EXIT WHEN last IS NULL;
        -- The ids are of version 7, as the kernel's are: the time in
        -- milliseconds, then random bits.
        SELECT array_agg(l.id ORDER BY l.id),
               array_agg(encode(set_bit(set_bit(overlay(
                   uuid_send(gen_random_uuid())
                   PLACING substring(int8send((extract(epoch FROM clock_timestamp()) * 1000)::bigint) FROM 3)
                   FROM 1 FOR 6), 52, 1), 53, 1), 'hex')::uuid ORDER BY l.id)
        INTO items, revisions
        FROM (
            SELECT i.id FROM item i LEFT JOIN item_revision c ON c.id = i.current_revision_id
            WHERE i.id > after AND i.id <= last
              AND (c.id IS NULL OR c.title IS DISTINCT FROM i.title
                   OR c.fields IS DISTINCT FROM i.fields)
            ORDER BY i.id FOR NO KEY UPDATE OF i
        ) l;
        IF items IS NOT NULL THEN
            PERFORM keep_item_words(items, revisions, extract(epoch FROM clock_timestamp())::bigint,
                                    'These words had no version. Recorded by the upgrade.');
        END IF;
        COMMIT;
        after := last;
    END LOOP;
END;
$$;

-- An item's page does not show which version is current, so a write of that
-- alone, which is all the repair does to an item, queues nothing for the
-- static search index. The rest is `20261231185516`'s.
CREATE OR REPLACE FUNCTION search_index_queue_item() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- `search_vector` is not in the page: a comment write rewrites it, and
    -- queues the host itself, and a database search reindex leaves the static
    -- index alone.
    IF TG_OP = 'UPDATE' AND to_jsonb(OLD) - ARRAY['search_vector', 'current_revision_id']
                            = to_jsonb(NEW) - ARRAY['search_vector', 'current_revision_id'] THEN
        RETURN NEW;
    END IF;
    IF TG_OP = 'DELETE' THEN
        PERFORM search_index_queue_put(OLD.id, OLD.language, 2::smallint, 'item');
        RETURN OLD;
    END IF;
    PERFORM search_index_queue_put(NEW.id, NEW.language, 1::smallint, 'item');
    RETURN NEW;
END;
$$;
