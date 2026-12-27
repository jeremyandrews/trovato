-- Comments become items, 1 of 3: the places and the procedure (BG11 part 9).
--
-- After the three files a comment is an item of kind `comment`
-- (20261231094242_comment_items.sql) with the id it had. This file prepares the
-- move, in one transaction; `..._comments_into_items_move.sql` runs the
-- procedure in batches; `..._comments_into_items_checks.sql` checks that every
-- comment is there and replaces the table by a view.
--
-- What this file does:
--
--   1. Stops the upgrade when a comment has the id of an item, naming the ids:
--      ids imported into two tables from two systems can be equal, and one row
--      cannot be both. Stops it too when the type `comment` is a site's own.
--      Nothing is changed then, and the release before this still runs.
--   2. Gives every comment its thread key, in `comment_move`: siblings by date
--      and then id, parents before replies whatever their ids. The key is the
--      one `content::comment_kind` gives a comment posted now.
--   3. Refuses writes to `comment` from here on, so that nothing is written
--      behind the move. The site is stopped meanwhile (UPGRADING.md).
--   4. Moves what triggers did for the table to the items: the fold of a
--      thread into its host's search vector, the static search index's queue,
--      and the votes on a deleted comment.
--   5. The procedure.
DO $$
DECLARE
    taken TEXT;
    n BIGINT;
BEGIN
    SELECT count(*), string_agg(id::text, ', ' ORDER BY id) FILTER (WHERE at <= 20)
    INTO n, taken
    FROM (SELECT c.id, row_number() OVER (ORDER BY c.id) AS at
          FROM comment c JOIN item i ON i.id = c.id) both_tables;
    IF n > 0 THEN
        RAISE EXCEPTION '% comment(s) have the id of an item, and a comment becomes an item with its own id: %', n, taken
            USING HINT = 'Nothing was changed. Give each of these comments another id, or delete it, with the release before this one (UPGRADING.md), and start the upgrade again.';
    END IF;

    IF EXISTS (SELECT 1 FROM comment)
       AND NOT EXISTS (SELECT 1 FROM item_type WHERE type = 'comment' AND kind = 'comment') THEN
        RAISE EXCEPTION 'the content type "comment" is a type of this site''s own, and the comments need that name'
            USING HINT = 'Nothing was changed. Give the type another machine name with the release before this one (UPGRADING.md), and start the upgrade again.';
    END IF;
END
$$;

-- ---------------------------------------------------------------------------
-- Thread keys
-- ---------------------------------------------------------------------------

-- `content::comment_kind::segment`: a length digit and the number in base 36.
CREATE FUNCTION comment_move_segment(n BIGINT) RETURNS TEXT
LANGUAGE plpgsql IMMUTABLE STRICT AS $$
DECLARE
    digits TEXT := '';
BEGIN
    LOOP
        digits := substr('0123456789abcdefghijklmnopqrstuvwxyz', (n % 36)::int + 1, 1) || digits;
        n := n / 36;
        EXIT WHEN n = 0;
    END LOOP;
    RETURN length(digits)::text || digits;
END;
$$;

-- The number a segment holds.
CREATE FUNCTION comment_move_number(segment TEXT) RETURNS BIGINT
LANGUAGE plpgsql IMMUTABLE STRICT AS $$
DECLARE
    n BIGINT := 0;
    digit TEXT;
BEGIN
    FOREACH digit IN ARRAY string_to_array(substr(segment, 2), NULL) LOOP
        n := n * 36 + strpos('0123456789abcdefghijklmnopqrstuvwxyz', digit) - 1;
    END LOOP;
    RETURN n;
END;
$$;

-- Each comment's segment among its siblings. A parent on another item is no
-- parent: the comment starts a thread on its own item. A host that has comment
-- items already keeps them first.
CREATE TABLE comment_move_place AS
SELECT c.id, c.item_id AS host_id, p.id AS parent_id, c.status = 1 AS published,
       comment_move_segment(
           row_number() OVER (PARTITION BY c.item_id, p.id ORDER BY c.created, c.id)
           + CASE WHEN p.id IS NULL THEN COALESCE(had.last, 0) ELSE 0 END) AS segment
FROM comment c
LEFT JOIN comment p ON p.id = c.parent_id AND p.item_id = c.item_id
LEFT JOIN (
    SELECT host_id, max(comment_move_number(split_part(thread, '.', 1))) AS last
    FROM item WHERE host_id IS NOT NULL AND kind = 1 GROUP BY host_id
) had ON had.host_id = c.item_id;
CREATE INDEX comment_move_place_parent ON comment_move_place (parent_id);
ANALYZE comment_move_place;

-- `visible`: published, with every comment above it published.
CREATE TABLE comment_move (
    id UUID NOT NULL UNIQUE,
    host_id UUID NOT NULL,
    thread TEXT COLLATE "C" NOT NULL,
    visible BOOLEAN NOT NULL
);
INSERT INTO comment_move (id, host_id, thread, visible)
WITH RECURSIVE tree AS (
    SELECT id, host_id, segment AS thread, published AS visible
    FROM comment_move_place WHERE parent_id IS NULL
    UNION ALL
    SELECT p.id, p.host_id, t.thread || '.' || p.segment, t.visible AND p.published
    FROM tree t JOIN comment_move_place p ON p.parent_id = t.id
)
SELECT id, host_id, thread, visible FROM tree;

DO $$
DECLARE
    deep UUID;
    lost BIGINT;
BEGIN
    -- An index entry holds about 2,700 bytes: some 900 levels of replies.
    SELECT id INTO deep FROM comment_move WHERE length(thread) > 2600 LIMIT 1;
    IF deep IS NOT NULL THEN
        RAISE EXCEPTION 'comment % is deeper in its thread than a thread can be', deep;
    END IF;
    SELECT (SELECT count(*) FROM comment) - (SELECT count(*) FROM comment_move) INTO lost;
    IF lost <> 0 THEN
        RAISE EXCEPTION '% comment(s) have no place in a thread: a comment answers itself through its replies', lost;
    END IF;
END
$$;
DROP TABLE comment_move_place;
-- The order the procedure moves them in: a parent before its replies.
ALTER TABLE comment_move ADD PRIMARY KEY (host_id, thread);
ANALYZE comment_move;

-- ---------------------------------------------------------------------------
-- Nothing is written to the table any more
-- ---------------------------------------------------------------------------

CREATE FUNCTION comment_read_only() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'comments are items: "comment" is only read (% refused)', TG_OP
        USING HINT = 'Write a comment with the item API (save-item), or through the comment routes.';
END;
$$;
CREATE TRIGGER comment_read_only BEFORE INSERT OR UPDATE OR DELETE ON comment
    FOR EACH STATEMENT EXECUTE FUNCTION comment_read_only();

-- ---------------------------------------------------------------------------
-- What the table's triggers did
-- ---------------------------------------------------------------------------

-- The words of the comments a visitor of `p_host` sees. Read in thread order:
-- a comment is seen when it is published and the comment above it is seen, and
-- one whose parent is gone is not.
CREATE FUNCTION comment_words(p_host UUID) RETURNS TEXT
LANGUAGE plpgsql STABLE AS $$
DECLARE
    c RECORD;
    -- The key of the comment seen at each level above the current one.
    seen TEXT[] := '{}';
    words TEXT[] := '{}';
    level INT;
BEGIN
    FOR c IN
        SELECT thread, status, title, fields->'body'->>'value' AS body FROM item
        WHERE host_id = p_host AND kind = 1 ORDER BY thread
    LOOP
        level := length(c.thread) - length(replace(c.thread, '.', '')) + 1;
        IF c.status = 1
           AND (level = 1 OR seen[level - 1] = left(c.thread, length(c.thread) - strpos(reverse(c.thread), '.'))) THEN
            seen := seen[1:level - 1] || c.thread;
            words := array_append(words, concat_ws(' ', NULLIF(c.title, ''), c.body));
        ELSE
            seen := seen[1:level - 1];
        END IF;
    END LOOP;
    RETURN array_to_string(words, ' ');
END;
$$;

-- 20261231003700_search_vector_skips_limited_fields.sql with two changes: the
-- words of the comments come from the comment items (`comment_words`), and the
-- function never scans a table. A session keeps the plans it made first; made
-- while `item` was empty they would scan it, and an import would read every
-- item before it for each item it writes.
CREATE OR REPLACE FUNCTION item_search_vector(
    p_id UUID,
    p_type TEXT,
    p_title TEXT,
    p_fields JSONB
) RETURNS tsvector AS $$
DECLARE
    field RECORD;
    vector tsvector;
    field_value TEXT;
    comment_text TEXT;
    switches JSONB;
    item_comment_mode TEXT;
    type_settings JSONB;
    kind_searchable BOOLEAN;
BEGIN
    SELECT it.settings, k.searchable INTO type_settings, kind_searchable
    FROM item_type it
    LEFT JOIN item_kind k ON k.name = it.kind
    WHERE it.type = p_type;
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
            FROM item_type it,
                 jsonb_array_elements(
                     CASE WHEN jsonb_typeof(it.settings->'fields') = 'array'
                          THEN it.settings->'fields' ELSE '[]'::jsonb END
                 ) AS def
            WHERE it.type = p_type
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
                FROM jsonb_array_elements(p_fields->field.field_name) AS elem;
            ELSE
                field_value := p_fields->field.field_name->>'title';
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
$$ LANGUAGE plpgsql STABLE SET enable_seqscan = off;

-- A write of comments folds the words of each host's thread into the host's
-- search vector again, and queues the host, never the comment, for the static
-- search index. Once for each host a statement touches, however many of its
-- comments it wrote; not at all when a visitor saw none of them.
CREATE FUNCTION comment_hosts_written(p_hosts UUID[]) RETURNS VOID LANGUAGE plpgsql AS $$
DECLARE
    host UUID;
BEGIN
    IF p_hosts IS NULL OR current_setting('trovato.comment_move', true) = 'on' THEN
        RETURN;
    END IF;
    -- A host deleted with its comments is no longer here.
    FOR host IN SELECT id FROM item WHERE id = ANY(p_hosts) ORDER BY id LOOP
        UPDATE item SET search_vector = item_search_vector(id, type, title, fields) WHERE id = host;
        PERFORM search_index_queue_put(host, NULL, 1::smallint, 'comment');
    END LOOP;
END;
$$;

CREATE FUNCTION comment_items_written() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM comment_hosts_written(
        (SELECT array_agg(DISTINCT host_id) FROM written WHERE kind = 1 AND status = 1));
    RETURN NULL;
END;
$$;
CREATE FUNCTION comment_items_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM comment_hosts_written(
        (SELECT array_agg(DISTINCT n.host_id) FROM after_write n JOIN before_write o ON o.id = n.id
         WHERE n.kind = 1 AND (n.status = 1 OR o.status = 1)
           AND (n.status, n.title, n.fields, n.thread)
               IS DISTINCT FROM (o.status, o.title, o.fields, o.thread)));
    RETURN NULL;
END;
$$;
CREATE TRIGGER item_comments_inserted AFTER INSERT ON item
    REFERENCING NEW TABLE AS written
    FOR EACH STATEMENT EXECUTE FUNCTION comment_items_written();
CREATE TRIGGER item_comments_deleted AFTER DELETE ON item
    REFERENCING OLD TABLE AS written
    FOR EACH STATEMENT EXECUTE FUNCTION comment_items_written();
CREATE TRIGGER item_comments_updated AFTER UPDATE ON item
    REFERENCING OLD TABLE AS before_write NEW TABLE AS after_write
    FOR EACH STATEMENT EXECUTE FUNCTION comment_items_changed();

-- An item queues itself, a comment does not.
CREATE OR REPLACE FUNCTION search_index_queue_item() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- `search_vector` is not in the page: a comment write rewrites it, and
    -- queues the host itself, and a database search reindex leaves the static
    -- index alone.
    IF TG_OP = 'UPDATE' AND to_jsonb(OLD) - 'search_vector' = to_jsonb(NEW) - 'search_vector' THEN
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
CREATE OR REPLACE TRIGGER item_search_index_queue_insert
    AFTER INSERT ON item FOR EACH ROW
    WHEN (NEW.kind <> 1 AND NEW.status = 1
          AND NEW.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid)
    EXECUTE FUNCTION search_index_queue_item();
CREATE OR REPLACE TRIGGER item_search_index_queue_update
    AFTER UPDATE ON item FOR EACH ROW
    WHEN (NEW.kind <> 1
          AND ((OLD.status = 1 AND OLD.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid)
               OR (NEW.status = 1 AND NEW.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid))
          AND OLD.* IS DISTINCT FROM NEW.*)
    EXECUTE FUNCTION search_index_queue_item();
CREATE OR REPLACE TRIGGER item_search_index_queue_delete
    AFTER DELETE ON item FOR EACH ROW
    WHEN (OLD.kind <> 1 AND OLD.status = 1
          AND OLD.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid)
    EXECUTE FUNCTION search_index_queue_item();

-- A vote on a comment still says `comment`.
CREATE OR REPLACE TRIGGER vote_purge_item AFTER DELETE ON item
    FOR EACH ROW WHEN (OLD.kind <> 1) EXECUTE FUNCTION vote_purge_target('item');
CREATE TRIGGER vote_purge_comment_item AFTER DELETE ON item
    FOR EACH ROW WHEN (OLD.kind = 1) EXECUTE FUNCTION vote_purge_target('comment');

-- ---------------------------------------------------------------------------
-- The move
-- ---------------------------------------------------------------------------

-- Move the comments, `batch` at a time, each batch committed on its own. Run
-- again after an interruption it walks past what is there: a comment is moved
-- when an item with its id is a comment of its host, never by the id alone.
CREATE PROCEDURE comments_into_items(batch INT)
LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    from_host UUID := '00000000-0000-0000-0000-000000000000';
    from_thread TEXT := '';
    ids UUID[];
    hosts UUID[];
    threads TEXT[];
BEGIN
    LOOP
        SELECT array_agg(b.id), array_agg(b.host_id), array_agg(b.thread)
        INTO ids, hosts, threads
        FROM (
            SELECT m.id, m.host_id, m.thread FROM comment_move m
            WHERE (m.host_id, m.thread) > (from_host, from_thread COLLATE "C")
            ORDER BY m.host_id, m.thread LIMIT batch
        ) b;
        EXIT WHEN ids IS NULL;
        from_host := hosts[cardinality(hosts)];
        from_thread := threads[cardinality(threads)];
        -- What the triggers above do for a comment is there already: the move
        -- changes no page and no word.
        PERFORM set_config('trovato.comment_move', 'on', true);
        -- One lookup by the primary key for each comment. `kind` is looked at in
        -- the row, not asked for: the partial indexes on comments hold nothing
        -- when the plan is made, and would be walked whole once they are full.
        SELECT array_agg(c.id) INTO ids FROM unnest(ids, hosts) AS c(id, host_id)
        WHERE (SELECT CASE WHEN i.kind = 1 THEN i.host_id END FROM item i WHERE i.id = c.id)
              IS DISTINCT FROM c.host_id;
        IF ids IS NOT NULL THEN
            INSERT INTO item (id, current_revision_id, type, title, author_id, status, created,
                              changed, promote, sticky, fields, stage_id, language, item_group_id,
                              tenant_id, host_id, thread)
            SELECT c.id, NULL, 'comment', COALESCE(c.subject, ''), c.author_id,
                   -- A status nothing knows is one nobody sees.
                   CASE WHEN c.status BETWEEN 0 AND 3 THEN c.status ELSE 0 END,
                   c.created, c.changed, 0, 0,
                   jsonb_build_object('body', jsonb_build_object('value', c.body, 'format', c.body_format))
                   || CASE WHEN strpos(m.thread, '.') > 0
                           THEN jsonb_build_object('parent', c.parent_id) ELSE '{}'::jsonb END
                   || CASE WHEN c.tombstone
                           THEN jsonb_build_object('tombstone', true) ELSE '{}'::jsonb END,
                   live, host.language, c.id, c.tenant_id, m.host_id, m.thread
            FROM comment_move m
            JOIN comment c ON c.id = m.id
            JOIN item host ON host.id = m.host_id
            WHERE m.id = ANY(ids)
            ORDER BY m.host_id, m.thread;
            -- One revision each: what the comment says, since it last changed.
            WITH made AS (
                INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created,
                                           log, tenant_id)
                SELECT gen_random_uuid(), i.id, i.author_id, i.title, i.status, i.fields, i.changed,
                       'Initial revision', i.tenant_id
                FROM item i WHERE i.id = ANY(ids)
                RETURNING id, item_id
            )
            UPDATE item i SET current_revision_id = made.id FROM made WHERE i.id = made.item_id;
            -- A reply refers to the comment it answers.
            INSERT INTO item_reference (target_id, source_id, field, stage_id,
                                        source_live_published, tenant_id)
            SELECT (i.fields->>'parent')::uuid, i.id, 'parent', live, i.status = 1, i.tenant_id
            FROM item i WHERE i.id = ANY(ids) AND i.fields ? 'parent'
            ON CONFLICT DO NOTHING;
        END IF;
        PERFORM set_config('trovato.comment_move', 'off', true);
        COMMIT;
    END LOOP;
END;
$$;
