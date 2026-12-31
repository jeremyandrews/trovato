-- Tags become items, 1 of 3: the checks, the work tables and the procedure
-- (BG11 part 13).
--
-- After the three files every tag of every category but the workflow stages
-- is an item of kind `tag` (20270101144826_tag_items.sql) with the id it had,
-- in its category, on its site, with its label, description, slug, weight,
-- dates and parents. This file prepares the move, in one transaction;
-- `..._tags_into_items_move.sql` runs the procedure in batches;
-- `..._tags_into_items_checks.sql` checks that every tag is there, removes
-- the moved rows and leaves the old names to read.
--
-- What this file does:
--
--   1. Stops the upgrade when a tag has the id of an item, naming the ids:
--      ids imported into two tables from two systems can be equal, and one row
--      cannot be both. Stops it too when a category names a tag type that is
--      not a type of kind `tag`. Nothing is changed then, and the release
--      before this still runs.
--   2. Lists the tags to move in `tag_move`, and their links to their parents
--      in `tag_move_parent`. The stages stay rows of `category_tag` and are
--      not read.
--   3. Cuts every cycle of the old links: the release before stored a link
--      without asking whether it made a tag its own ancestor, and an item
--      cannot have one. Walking up from each tag in the order of its id, and
--      from each tag to its parents in the order of theirs, the link that comes
--      back to a tag of the walk is cut: the same link on every run. Each cut
--      is raised as a notice and written in the moved tag's revision log.
--      Every other link moves as it is, a parent in another category and a
--      parent in a flat category too: a value a save leaves alone is not
--      judged again (`content::tag_kind::row_effects`).
--   4. Refuses writes to the tags of `category_tag` and to its hierarchy from
--      here on, so that nothing is written behind the move. The site is
--      stopped meanwhile (UPGRADING.md). The stages are written as before.
--   5. The procedure.

-- ---------------------------------------------------------------------------
-- 1. What stops the upgrade
-- ---------------------------------------------------------------------------

DO $$
DECLARE
    taken TEXT;
    n BIGINT;
    bad TEXT;
BEGIN
    SELECT count(*), string_agg(id::text, ', ' ORDER BY id) FILTER (WHERE at <= 20)
    INTO n, taken
    FROM (SELECT t.id, row_number() OVER (ORDER BY t.id) AS at
          FROM category_tag t JOIN item i ON i.id = t.id
          WHERE t.category_id <> 'stages') both_tables;
    IF n > 0 THEN
        RAISE EXCEPTION '% tag(s) have the id of an item, and a tag becomes an item with its own id: %', n, taken
            USING HINT = 'Nothing was changed. Give each of these tags or items another id, or delete it, with the release before this one (UPGRADING.md), and start the upgrade again.';
    END IF;

    -- A tag item written since tags could be items (a plugin's save-item)
    -- may hold a slug a tag of the old table holds in its category on its
    -- site: one slug cannot be both, and the move would stop in a batch.
    SELECT count(*), string_agg(id::text || ' (' || category_id || ', ' || slug || ')', ', '
                                ORDER BY id) FILTER (WHERE at <= 20)
    INTO n, taken
    FROM (SELECT t.id, t.category_id, t.slug::text AS slug,
                 row_number() OVER (ORDER BY t.id) AS at
          FROM category_tag t
          WHERE t.category_id <> 'stages' AND t.slug IS NOT NULL
            AND EXISTS (SELECT 1 FROM item i
                        WHERE i.category_id = t.category_id AND i.tenant_id = t.tenant_id
                          AND COALESCE(i.fields->'slug'->>'value', i.fields->>'slug') = t.slug
                          AND i.id <> t.id)) clashing;
    IF n > 0 THEN
        RAISE EXCEPTION '% tag(s) have the slug of a tag item of their category on their site: %', n, taken
            USING HINT = 'Nothing was changed. Give each of these tags or tag items another slug, or delete it, with the release before this one (UPGRADING.md), and start the upgrade again.';
    END IF;

    SELECT string_agg(DISTINCT c.id || ' (' || c.tag_type || ')', ', ')
    INTO bad
    FROM category c
    -- Each site a tag of the category is on reads the type as its own site
    -- does (`item_type_of`, 20270102074703).
    JOIN (SELECT DISTINCT category_id, tenant_id FROM category_tag
          WHERE category_id <> 'stages') s ON s.category_id = c.id
    WHERE NOT EXISTS (SELECT 1 FROM item_type_of(s.tenant_id, c.tag_type) y
                      WHERE y.kind = 'tag');
    IF bad IS NOT NULL THEN
        RAISE EXCEPTION 'these categories name a tag type that is not a type of kind tag: %', bad
            USING HINT = 'Nothing was changed. Set their tag_type to ''tag'' and start the upgrade again.';
    END IF;
END
$$;

-- ---------------------------------------------------------------------------
-- 2. The work tables
-- ---------------------------------------------------------------------------

-- The tags to move, by id, and what each one's revision says.
CREATE TABLE tag_move (
    id  UUID PRIMARY KEY,
    log TEXT NOT NULL DEFAULT 'Initial revision'
);
INSERT INTO tag_move (id)
SELECT id FROM category_tag WHERE category_id <> 'stages';
ANALYZE tag_move;

-- The links to write, a tag and one of its parents. A parent that is a stage
-- is no tag, and no link.
CREATE TABLE tag_move_parent (
    tag_id    UUID NOT NULL,
    parent_id UUID NOT NULL,
    PRIMARY KEY (tag_id, parent_id)
);
INSERT INTO tag_move_parent (tag_id, parent_id)
SELECT DISTINCT h.tag_id, h.parent_id
FROM category_tag_hierarchy h
JOIN tag_move t ON t.id = h.tag_id
JOIN tag_move p ON p.id = h.parent_id;
CREATE INDEX tag_move_parent_parent ON tag_move_parent (parent_id);
ANALYZE tag_move_parent;

-- ---------------------------------------------------------------------------
-- 3. The cycles
-- ---------------------------------------------------------------------------

DO $$
DECLARE
    rounds INT := 0;
    added BIGINT;
    start UUID;
    top UUID;
    p UUID;
    walk UUID[];
    at INT[];
    up UUID[];
    n INT;
    cuts BIGINT := 0;
BEGIN
    -- The tags that are on no cycle and under none: those with no parent, and
    -- those whose every parent is one of them, a level a round.
    CREATE TEMPORARY TABLE tag_move_safe (id UUID PRIMARY KEY) ON COMMIT DROP;
    INSERT INTO tag_move_safe
    SELECT t.id FROM tag_move t
    WHERE NOT EXISTS (SELECT 1 FROM tag_move_parent e WHERE e.tag_id = t.id);
    LOOP
        INSERT INTO tag_move_safe
        SELECT e.tag_id FROM tag_move_parent e
        WHERE NOT EXISTS (SELECT 1 FROM tag_move_safe s WHERE s.id = e.tag_id)
        GROUP BY e.tag_id
        HAVING bool_and(EXISTS (SELECT 1 FROM tag_move_safe s WHERE s.id = e.parent_id));
        GET DIAGNOSTICS added = ROW_COUNT;
        rounds := rounds + 1;
        EXIT WHEN added = 0;
    END LOOP;

    -- The rest, walked up in order. 0: not reached, 1: on the walk, 2: done.
    CREATE TEMPORARY TABLE tag_move_left (id UUID PRIMARY KEY, state SMALLINT NOT NULL DEFAULT 0)
        ON COMMIT DROP;
    INSERT INTO tag_move_left (id)
    SELECT t.id FROM tag_move t
    WHERE NOT EXISTS (SELECT 1 FROM tag_move_safe s WHERE s.id = t.id);
    FOR start IN SELECT id FROM tag_move_left ORDER BY id LOOP
        CONTINUE WHEN (SELECT state FROM tag_move_left WHERE id = start) <> 0;
        walk := ARRAY[start];
        at := ARRAY[0];
        UPDATE tag_move_left SET state = 1 WHERE id = start;
        WHILE cardinality(walk) > 0 LOOP
            n := cardinality(walk);
            top := walk[n];
            SELECT array_agg(e.parent_id ORDER BY e.parent_id) INTO up
            FROM tag_move_parent e JOIN tag_move_left l ON l.id = e.parent_id
            WHERE e.tag_id = top;
            IF at[n] >= COALESCE(cardinality(up), 0) THEN
                UPDATE tag_move_left SET state = 2 WHERE id = top;
                walk := walk[1:n - 1];
                at := at[1:n - 1];
                CONTINUE;
            END IF;
            at[n] := at[n] + 1;
            p := up[at[n]];
            CASE (SELECT state FROM tag_move_left WHERE id = p)
                WHEN 1 THEN
                    DELETE FROM tag_move_parent WHERE tag_id = top AND parent_id = p;
                    -- The list of parents is read again on the next pass, one
                    -- shorter: the parent after the cut one takes its place.
                    at[n] := at[n] - 1;
                    UPDATE tag_move
                    SET log = CASE WHEN log = 'Initial revision' THEN 'Initial revision.' ELSE log END
                              || ' The parent ' || p
                              || ' was dropped: with it this tag was its own ancestor.'
                    WHERE id = top;
                    cuts := cuts + 1;
                    RAISE NOTICE 'tags move: the link of tag % to its parent % closed a cycle and is cut', top, p;
                WHEN 0 THEN
                    UPDATE tag_move_left SET state = 1 WHERE id = p;
                    walk := walk || p;
                    at := at || 0;
                ELSE
                    NULL;
            END CASE;
        END LOOP;
    END LOOP;
    IF cuts > 0 THEN
        RAISE NOTICE 'tags move: % link(s) cut, each written in its tag''s revision log', cuts;
    END IF;

    -- No cycle is left: with the cuts, every tag of the walk is safe, a level
    -- a round. A tag that is not is on a cycle, and stops the upgrade. A tag
    -- whose every link was cut is a root now.
    INSERT INTO tag_move_safe
    SELECT l.id FROM tag_move_left l
    WHERE NOT EXISTS (SELECT 1 FROM tag_move_parent e WHERE e.tag_id = l.id);
    LOOP
        INSERT INTO tag_move_safe
        SELECT e.tag_id FROM tag_move_parent e
        WHERE NOT EXISTS (SELECT 1 FROM tag_move_safe s WHERE s.id = e.tag_id)
        GROUP BY e.tag_id
        HAVING bool_and(EXISTS (SELECT 1 FROM tag_move_safe s WHERE s.id = e.parent_id));
        GET DIAGNOSTICS added = ROW_COUNT;
        EXIT WHEN added = 0;
    END LOOP;
    SELECT l.id INTO top FROM tag_move_left l
    WHERE NOT EXISTS (SELECT 1 FROM tag_move_safe s WHERE s.id = l.id)
    ORDER BY l.id LIMIT 1;
    IF top IS NOT NULL THEN
        RAISE EXCEPTION 'tags move: the tag % is still on a cycle of its parents after the cuts', top
            USING HINT = 'Nothing was changed. Report this: the cutting of cycles missed one.';
    END IF;
END
$$;

-- ---------------------------------------------------------------------------
-- 4. Nothing is written to the tags of the old tables any more
-- ---------------------------------------------------------------------------

CREATE FUNCTION category_tag_moved() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' AND NEW.category_id = 'stages'
       OR TG_OP = 'UPDATE' AND OLD.category_id = 'stages' AND NEW.category_id = 'stages'
       OR TG_OP = 'DELETE' AND OLD.category_id = 'stages' THEN
        RETURN COALESCE(NEW, OLD);
    END IF;
    RAISE EXCEPTION 'tags are items: the tags of "category_tag" are only read (% refused)', TG_OP
        USING HINT = 'Write a tag through the category service, the category routes or the item API (save-item).';
END;
$$;
CREATE TRIGGER category_tag_moved BEFORE INSERT OR UPDATE OR DELETE ON category_tag
    FOR EACH ROW EXECUTE FUNCTION category_tag_moved();

CREATE FUNCTION category_tag_hierarchy_moved() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'tags are items: "category_tag_hierarchy" is only read (% refused)', TG_OP
        USING HINT = 'A tag''s parents are its parent field: write the tag.';
END;
$$;
CREATE TRIGGER category_tag_hierarchy_moved BEFORE INSERT OR UPDATE OR DELETE ON category_tag_hierarchy
    FOR EACH STATEMENT EXECUTE FUNCTION category_tag_hierarchy_moved();

-- ---------------------------------------------------------------------------
-- 5. The move
-- ---------------------------------------------------------------------------

-- Move the tags, `batch` at a time by id, each batch committed on its own,
-- then their links, `batch` at a time: a link names two items, so it is
-- written once both are there. Run again after an interruption it walks past
-- what is there: a tag is moved when an item with its id is a tag of its
-- category, never by the id alone, and a link is written once.
--
-- The move sends no tap and queues no search work: a tag item is no content
-- (`item_search_index_queue_insert` is for kind 0), and its type has no page.
CREATE PROCEDURE tags_into_items(batch INT)
LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    after_id UUID;
    after_tag UUID := '00000000-0000-0000-0000-000000000000';
    after_parent UUID := '00000000-0000-0000-0000-000000000000';
    ids UUID[];
    tags UUID[];
    parents UUID[];
BEGIN
    LOOP
        SELECT array_agg(b.id) INTO ids
        FROM (SELECT m.id FROM tag_move m
              -- From the lowest id there is, itself included, on the first batch.
              WHERE m.id >= COALESCE(after_id, '00000000-0000-0000-0000-000000000000')
                AND m.id IS DISTINCT FROM after_id
              ORDER BY m.id LIMIT batch) b;
        EXIT WHEN ids IS NULL;
        after_id := ids[cardinality(ids)];
        -- One lookup by the primary key for each tag.
        SELECT array_agg(t.id) INTO ids FROM category_tag t
        WHERE t.id = ANY(ids)
          AND (SELECT CASE WHEN i.kind = 2 THEN i.category_id END FROM item i WHERE i.id = t.id)
              IS DISTINCT FROM t.category_id;
        IF ids IS NOT NULL THEN
            -- Each with one revision, what the tag says since it last changed,
            -- in the same statement: the two foreign keys between the rows are
            -- checked at its end, when both are there.
            WITH moving AS (
                SELECT t.id, c.tag_type, t.label, t.created, t.changed, t.tenant_id,
                       t.category_id, m.log, gen_random_uuid() AS revision,
                       jsonb_build_object('weight', t.weight)
                       || CASE WHEN t.description IS NOT NULL
                               THEN jsonb_build_object('description', t.description)
                               ELSE '{}'::jsonb END
                       || CASE WHEN t.slug IS NOT NULL
                               THEN jsonb_build_object('slug', t.slug) ELSE '{}'::jsonb END
                       || COALESCE((SELECT jsonb_build_object('parent',
                                              jsonb_agg(e.parent_id::text ORDER BY e.parent_id))
                                    FROM tag_move_parent e WHERE e.tag_id = t.id), '{}'::jsonb)
                       AS fields
                FROM category_tag t
                JOIN category c ON c.id = t.category_id
                JOIN tag_move m ON m.id = t.id
                WHERE t.id = ANY(ids)
            ), revisions AS (
                INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created,
                                           log, tenant_id)
                SELECT revision, id, '00000000-0000-0000-0000-000000000000', label, 1, fields,
                       changed, log, tenant_id
                FROM moving
            )
            INSERT INTO item (id, current_revision_id, type, title, author_id, status, created,
                              changed, promote, sticky, fields, stage_id, language, item_group_id,
                              tenant_id, category_id)
            SELECT id, revision, tag_type, label, '00000000-0000-0000-0000-000000000000', 1,
                   created, changed, 0, 0, fields, live, 'en', id, tenant_id, category_id
            FROM moving
            ORDER BY id;
        END IF;
        COMMIT;
    END LOOP;

    LOOP
        SELECT array_agg(b.tag_id), array_agg(b.parent_id) INTO tags, parents
        FROM (SELECT e.tag_id, e.parent_id FROM tag_move_parent e
              WHERE (e.tag_id, e.parent_id) > (after_tag, after_parent)
              ORDER BY e.tag_id, e.parent_id LIMIT batch) b;
        EXIT WHEN tags IS NULL;
        after_tag := tags[cardinality(tags)];
        after_parent := parents[cardinality(parents)];
        -- The index of the field, as every tag write keeps it, and the
        -- reference the field makes, as every write of a reference field does.
        INSERT INTO item_tag_parent (tag_id, parent_id, tenant_id)
        SELECT l.tag_id, l.parent_id, i.tenant_id
        FROM unnest(tags, parents) AS l(tag_id, parent_id)
        JOIN item i ON i.id = l.tag_id
        ON CONFLICT DO NOTHING;
        INSERT INTO item_reference (target_id, source_id, field, stage_id,
                                    source_live_published, tenant_id)
        SELECT l.parent_id, l.tag_id, 'parent', live, TRUE, i.tenant_id
        FROM unnest(tags, parents) AS l(tag_id, parent_id)
        JOIN item i ON i.id = l.tag_id
        ON CONFLICT DO NOTHING;
        COMMIT;
    END LOOP;
END;
$$;
