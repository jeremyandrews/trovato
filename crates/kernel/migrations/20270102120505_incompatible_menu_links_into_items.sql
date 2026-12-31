-- Menu links become items, 1 of 3: the plan and the procedure (BG15 part 20).
--
-- After the three files a row of `menu_link` is an item of kind `menu_link`
-- (20270101002830_menu_link_items.sql) under the id the link had. This file works
-- out what each link becomes, in one transaction; `..._into_items_move.sql` runs
-- the procedure in batches; `..._into_items_checks.sql` checks that every link is
-- there, site by site, and drops the table.
--
-- What a link becomes: its text is the item's title, a hidden link is an item
-- that is not published, and its place is in the item's fields:
--
--   `link`     where it leads: `{"target_item": id}` for a page of its site,
--              named by `/item/{id}` or by an address it has on Live, with no
--              query and no fragment, or `{"uri": path}`, exactly as it was
--   `parent`   the link of the same menu it is under
--   `weight`   its place among its neighbours
--
-- and three keys its type does not declare, so no form shows them:
--
--   `_path`    how a link to a page was written. It is drawn so for as long as it
--              leads to that page
--   `_under`   the link of another menu it was under. It is drawn at the top of
--              its own menu, and goes when that one is hidden, as ever
--   `_plugin`  the plugin that owns it, when that is not the core
--
-- What this file does:
--
--   1. Stops the upgrade, naming the links, when an item has a link's id. This file
--      changes nothing then; earlier files of the same upgrade have run, so the
--      release before this one may not run on the database any more (UPGRADING.md).
--   2. Writes down in `menu_link_move` what each link becomes. A loop is cut at
--      its link with the greatest id, which is kept and not shown: none of its
--      links was ever drawn.
--   3. Gives a menu its record when it has none, and the levels its links need.
--   4. Says in the log, as a warning naming the link and its site, each thing it
--      did not carry over as it stood (UPGRADING.md lists them).
--   5. Refuses writes to `menu_link` from here on, so that nothing is written
--      behind the move. The site is stopped meanwhile (UPGRADING.md).
--   6. The procedure.

LOCK TABLE menu_link IN SHARE ROW EXCLUSIVE MODE;

DO $$
DECLARE
    taken RECORD;
BEGIN
    SELECT count(*) AS links,
           (array_agg(format('%s ("%s")', l.id, l.title) ORDER BY l.id))[1:20] AS named
    INTO taken FROM menu_link l JOIN item i ON i.id = l.id;
    IF taken.links > 0 THEN
        RAISE EXCEPTION 'This upgrade makes every menu link an item, and % menu link(s) have the id of an item that is there already: %. Give each such link another id, then run the migrations again.', taken.links, array_to_string(taken.named, ', ')
            USING ERRCODE = 'unique_violation';
    END IF;
END
$$;

-- ---------------------------------------------------------------------------
-- Which page a path leads to
-- ---------------------------------------------------------------------------

-- The item of `site` that a link written `path` leads to: the one `/item/{id}`
-- names, or the one that has the address on Live. Of two pages with one address
-- in two languages it is the page the address leads to: the default language's,
-- then the newest (`UrlAlias::sources_for_aliases`). NULL for every other path.
-- `models::menu_link_store` asks it for each link that is written.
CREATE FUNCTION menu_link_target(site UUID, path TEXT) RETURNS UUID
LANGUAGE sql STABLE AS $$
    SELECT i.id FROM item i
    WHERE i.tenant_id = site AND i.kind IN (SELECT k.code FROM item_kind k
                                          WHERE k.name NOT IN ('comment', 'menu_link', 'translation'))
      AND i.id = (
        SELECT CASE WHEN s.source ~ '^/item/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                    THEN substr(s.source, 7)::uuid END
        FROM (SELECT CASE WHEN path LIKE '/item/%' THEN path
                          WHEN path ~ '[?#]' THEN NULL
                          ELSE (SELECT a.source FROM url_alias a
                                WHERE a.tenant_id = site AND a.alias = path
                                  AND a.stage_id = '0193a5a0-0000-7000-8000-000000000001'
                                ORDER BY (a.language = (SELECT id FROM language WHERE is_default)) DESC,
                                         a.created DESC, a.id DESC
                                LIMIT 1) END AS source) s)
$$;

-- ---------------------------------------------------------------------------
-- The plan
-- ---------------------------------------------------------------------------

CREATE TABLE menu_link_move (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL,
    menu_name VARCHAR(64) NOT NULL,
    status SMALLINT NOT NULL,
    target UUID,
    -- The link of the same menu it is under, and the one of another menu.
    parent UUID,
    under UUID,
    -- How deep it is, from 1.
    level INT,
    cut BOOLEAN NOT NULL DEFAULT FALSE,
    notes TEXT[] NOT NULL DEFAULT '{}',
    fields JSONB
);

INSERT INTO menu_link_move (id, tenant_id, menu_name, status, target, parent, under, notes)
SELECT l.id, l.tenant_id, l.menu_name, CASE WHEN l.hidden THEN 0 ELSE 1 END,
       menu_link_target(l.tenant_id, l.path),
       CASE WHEN p.menu_name = l.menu_name AND p.tenant_id = l.tenant_id THEN p.id END,
       CASE WHEN p.menu_name <> l.menu_name AND p.tenant_id = l.tenant_id THEN p.id END,
       CASE WHEN p.tenant_id <> l.tenant_id
            THEN ARRAY[format('it was under the link "%s" (%s) of another site, which no page showed it under: it is at the top level now', p.title, p.id)]
            WHEN p.menu_name <> l.menu_name
            THEN ARRAY[format('it is under the link "%s" (%s) of another menu, %s: it is drawn at the top of its own, as before', p.title, p.id, p.menu_name)]
            ELSE '{}' END
FROM menu_link l LEFT JOIN menu_link p ON p.id = l.parent_id;

CREATE INDEX menu_link_move_parent ON menu_link_move (parent);
CREATE INDEX menu_link_move_level ON menu_link_move (level);
ANALYZE menu_link_move;

DO $$
DECLARE
    depth INT;
    at UUID;
    seen UUID[];
    ring UUID[];
    greatest UUID;
    loops INT := 0;
    one RECORD;
BEGIN
    UPDATE menu_link_move SET level = 1 WHERE parent IS NULL;
    LOOP
        -- Every link that hangs from the top, a level at a time.
        depth := 1;
        LOOP
            UPDATE menu_link_move m SET level = depth + 1 FROM menu_link_move p
            WHERE p.level = depth AND m.parent = p.id AND m.level IS NULL;
            EXIT WHEN NOT FOUND;
            depth := depth + 1;
        END LOOP;
        -- The rest are in a loop or under one: up from any of them to its loop.
        SELECT id INTO at FROM menu_link_move WHERE level IS NULL LIMIT 1;
        EXIT WHEN at IS NULL;
        seen := '{}';
        WHILE at <> ALL (seen) LOOP
            seen := seen || at;
            SELECT parent INTO at FROM menu_link_move WHERE id = at;
        END LOOP;
        ring := seen[array_position(seen, at):];
        SELECT r.id INTO greatest FROM unnest(ring) AS r(id) ORDER BY r.id DESC LIMIT 1;
        UPDATE menu_link_move m SET parent = NULL, level = 1, status = 0, cut = TRUE,
            notes = m.notes || format('it was in a loop of %s link(s), none of which was ever drawn: the loop is cut here, and the link is kept and not shown', cardinality(ring))
        WHERE m.id = greatest;
        loops := loops + 1;
    END LOOP;

    -- A link drawn at the top of its own menu though the one it is under, of
    -- another menu, was in a loop or under one: it stays drawn.
    IF loops > 0 THEN
        FOR one IN
            SELECT m.id FROM menu_link_move m
            WHERE m.under IS NOT NULL
              AND EXISTS (
                WITH RECURSIVE above(id) AS (
                    SELECT m.under
                    UNION
                    SELECT COALESCE(p.parent, p.under) FROM above a JOIN menu_link_move p ON p.id = a.id
                    WHERE COALESCE(p.parent, p.under) IS NOT NULL
                )
                SELECT 1 FROM above a JOIN menu_link_move p ON p.id = a.id WHERE p.cut)
              AND NOT EXISTS (
                WITH RECURSIVE above(id) AS (
                    SELECT m.under
                    UNION
                    SELECT p.parent_id FROM above a JOIN menu_link p ON p.id = a.id
                    WHERE p.parent_id IS NOT NULL AND p.tenant_id = m.tenant_id
                )
                SELECT 1 FROM above a JOIN menu_link p ON p.id = a.id WHERE p.hidden)
        LOOP
            UPDATE menu_link_move SET under = NULL,
                notes = ARRAY['it was under a link of another menu that was in a loop or under one: it is at the top level now, where it was drawn']
            WHERE id = one.id;
        END LOOP;
    END IF;
END
$$;

UPDATE menu_link_move m SET fields = jsonb_strip_nulls(jsonb_build_object(
    'link', CASE WHEN m.target IS NULL THEN jsonb_build_object('uri', l.path)
                 ELSE jsonb_build_object('target_item', m.target) END,
    'parent', m.parent,
    'weight', l.weight,
    '_path', CASE WHEN m.target IS NOT NULL THEN l.path END,
    '_under', m.under,
    '_plugin', NULLIF(l.plugin, 'core')))
FROM menu_link l WHERE l.id = m.id;
ALTER TABLE menu_link_move ALTER COLUMN fields SET NOT NULL;
ANALYZE menu_link_move;

-- ---------------------------------------------------------------------------
-- The menus
-- ---------------------------------------------------------------------------

DO $$
DECLARE
    one RECORD;
BEGIN
    -- In one order, as every writer of two menus locks them.
    FOR one IN
        SELECT m.tenant_id, m.menu_name, max(m.level) AS deepest, b.machine_name AS site
        FROM menu_link_move m JOIN tenant b ON b.id = m.tenant_id
        GROUP BY m.tenant_id, m.menu_name, b.machine_name ORDER BY m.tenant_id, m.menu_name
    LOOP
        PERFORM keep_menu(one.tenant_id, one.menu_name);
        -- As deep as its links are, and never deeper than a menu is drawn
        -- (`content::menu_tree::DEPTH_LIMIT`).
        UPDATE menu SET max_depth = LEAST(one.deepest, 16)
        WHERE tenant_id = one.tenant_id AND name = one.menu_name
          AND max_depth < LEAST(one.deepest, 16);
        IF one.deepest > 16 THEN
            RAISE WARNING 'the menu % of the site % has links % levels deep: it is given 16, the most a menu has; all are kept, and those deeper than 17 are, as before, not drawn', one.menu_name, one.site, one.deepest;
        END IF;
    END LOOP;

    FOR one IN
        SELECT l.title, l.id, b.machine_name AS site, note.text
        FROM menu_link_move m JOIN menu_link l ON l.id = m.id JOIN tenant b ON b.id = m.tenant_id
        CROSS JOIN LATERAL unnest(m.notes) WITH ORDINALITY AS note(text, at)
        ORDER BY b.machine_name, l.menu_name, l.id, note.at
    LOOP
        RAISE WARNING 'the menu link "%" (%) of the site %: %', one.title, one.id, one.site, one.text;
    END LOOP;
END
$$;

-- ---------------------------------------------------------------------------
-- Menu link items from before
-- ---------------------------------------------------------------------------

-- No page drew one: the menus of a page were the rows of the table. Drawn from
-- now on they would change a menu, so they are not shown until somebody says so.
DO $$
DECLARE
    now_at CONSTANT BIGINT := EXTRACT(EPOCH FROM NOW())::BIGINT;
    one RECORD;
    revision UUID;
BEGIN
    FOR one IN
        SELECT i.id, i.title, b.machine_name AS site FROM item i JOIN tenant b ON b.id = i.tenant_id
        WHERE i.kind = 7 AND i.status <> 0 ORDER BY b.machine_name, i.id
    LOOP
        revision := gen_random_uuid();
        INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                                   tenant_id, retention_days)
        SELECT revision, i.id, i.author_id, i.title, 0, i.fields, now_at,
               'Not shown: no page drew it before the upgrade', i.tenant_id, i.retention_days
        FROM item i WHERE i.id = one.id;
        UPDATE item SET status = 0, changed = now_at, current_revision_id = revision WHERE id = one.id;
        RAISE WARNING 'the menu link item "%" (%) of the site % was on no page before: it is kept and not shown', one.title, one.id, one.site;
    END LOOP;
END
$$;

-- ---------------------------------------------------------------------------
-- Nothing is written to the table any more
-- ---------------------------------------------------------------------------

CREATE FUNCTION menu_link_moved() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'menu links are items: "menu_link" is only read (% refused)', TG_OP
        USING HINT = 'Finish the upgrade: see UPGRADING.md.';
END;
$$;
CREATE TRIGGER menu_link_moved BEFORE INSERT OR UPDATE OR DELETE ON menu_link
    FOR EACH STATEMENT EXECUTE FUNCTION menu_link_moved();

-- A site's links go with it, as the rows of `menu_link` did.
CREATE FUNCTION tenant_menu_links_deleted() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM item WHERE tenant_id = OLD.id AND kind = 7;
    RETURN OLD;
END;
$$;
CREATE TRIGGER tenant_menu_links_deleted BEFORE DELETE ON tenant
    FOR EACH ROW EXECUTE FUNCTION tenant_menu_links_deleted();

-- ---------------------------------------------------------------------------
-- The move
-- ---------------------------------------------------------------------------

-- Walks the plan by id, `batch` links at a time, and commits after each batch:
-- first the items, then the references, since a link may be under one of a later
-- batch. No position is kept: an interrupted move, started again, passes over
-- what is done.
CREATE PROCEDURE menu_links_into_items(batch INT)
LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    nobody CONSTANT UUID := '00000000-0000-0000-0000-000000000000';
    site_language TEXT := COALESCE((SELECT id FROM language WHERE is_default), 'en');
    done UUID;
    ids UUID[];
BEGIN
    LOOP
        SELECT array_agg(b.id ORDER BY b.id) INTO ids
        FROM (SELECT id FROM menu_link_move WHERE done IS NULL OR id > done ORDER BY id LIMIT batch) b;
        EXIT WHEN ids IS NULL;
        done := ids[cardinality(ids)];
        SELECT array_agg(m.id) INTO ids FROM unnest(ids) AS m(id)
        WHERE NOT EXISTS (SELECT 1 FROM item i WHERE i.id = m.id);
        IF ids IS NOT NULL THEN
            INSERT INTO item (id, type, title, author_id, status, created, changed, promote, sticky,
                              fields, stage_id, language, item_group_id, tenant_id, menu_name)
            SELECT m.id, 'menu_link', l.title, nobody, m.status, l.created, l.changed, 0, 0,
                   m.fields, l.stage_id, site_language, m.id, m.tenant_id, m.menu_name
            FROM menu_link_move m JOIN menu_link l ON l.id = m.id WHERE m.id = ANY(ids);
            -- One revision each: what the link is, since it last changed.
            WITH made AS (
                INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created,
                                           log, tenant_id)
                SELECT gen_random_uuid(), i.id, i.author_id, i.title, i.status, i.fields, i.changed,
                       'Initial revision', i.tenant_id
                FROM item i WHERE i.id = ANY(ids)
                RETURNING id, item_id
            )
            UPDATE item i SET current_revision_id = made.id FROM made WHERE i.id = made.item_id;
        END IF;
        COMMIT;
    END LOOP;

    -- What each refers to, as `content::references` writes it. None is a public
    -- use: a link is no content.
    done := NULL;
    LOOP
        SELECT array_agg(b.id ORDER BY b.id) INTO ids
        FROM (SELECT id FROM menu_link_move WHERE done IS NULL OR id > done ORDER BY id LIMIT batch) b;
        EXIT WHEN ids IS NULL;
        done := ids[cardinality(ids)];
        INSERT INTO item_reference (target_id, source_id, field, stage_id, source_live_published,
                                    tenant_id)
        SELECT t.id, i.id, held.field, i.stage_id, i.stage_id = live AND i.status = 1, i.tenant_id
        FROM menu_link_move m JOIN item i ON i.id = m.id
        CROSS JOIN LATERAL (VALUES ('link', m.target), ('parent', m.parent)) AS held(field, target_id)
        JOIN item t ON t.id = held.target_id AND t.tenant_id = i.tenant_id
        WHERE m.id = ANY(ids) AND t.id <> i.id
        ON CONFLICT DO NOTHING;
        -- The media item whose file a link leads to.
        INSERT INTO item_reference (target_id, source_id, field, stage_id, source_live_published,
                                    tenant_id)
        SELECT DISTINCT media.id, i.id, 'link', i.stage_id, i.stage_id = live AND i.status = 1,
               i.tenant_id
        FROM menu_link_move m JOIN item i ON i.id = m.id
        CROSS JOIN LATERAL regexp_matches(m.fields->'link'->>'uri', '(?:local://|/files/)([A-Za-z0-9/_.~-]+)', 'g') AS path
        JOIN file_managed f ON f.tenant_id = i.tenant_id
            AND (f.uri = 'local://' || path[1] OR f.public_path = '/files/' || path[1])
        JOIN item media ON media.id = f.media_id AND media.tenant_id = i.tenant_id
        WHERE m.id = ANY(ids) AND m.fields->'link'->>'uri' ~ 'local://|/files/'
          AND left(path[1], 1) <> '/' AND strpos(path[1], '..') = 0
        ON CONFLICT DO NOTHING;
        COMMIT;
    END LOOP;
END;
$$;
