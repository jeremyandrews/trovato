-- The media item says it all: `file_reference` and `file_managed.alt_text` go
-- (BG15 part 6b).
--
-- A file's uses are the reference index's rows to its media item
-- (`item_reference`), and its alternative text is a field of its media item.
-- Before the two old places go, in one transaction:
--
--   1. A media item with no alternative text of its own, not marked
--      decorative, takes its file's, in a revision of its own. Words of its
--      own are never replaced. (The files move copied the text for the files
--      it made media items for; an item of the old type `media` still leaned
--      on its file's.)
--   2. Every permanent file that has no media item gets one, as the files move
--      gave one to the others: a picture placed in a text by its address, or a
--      file attached while no media type was installed. A temporary upload
--      stays as it is.
--   3. The uses of those files are recorded, from the items that hold them and
--      from each open stage revision.
--   4. The table and the column are dropped.
--
-- `media_type_ensure` stays: the kernel calls it when an item takes a file of a
-- family no media type accepts.
--
-- Incompatible, with planned downtime (`UPGRADING.md`): the previous release
-- reads and writes both.

-- The media type that takes files of `family` (`image`, `document`, `video` or
-- `audio`): the default type of that name; else `media_<family>`, what the
-- files move calls it where a site uses the name for a type of its own; else
-- any media type of the same source; else a new one, defined as `trovato_media`
-- defines it, under the first of those names that is free.
CREATE FUNCTION media_type_ensure(family TEXT) RETURNS TEXT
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
    SELECT t.type INTO chosen FROM item_type t
    WHERE t.kind = 'media' AND t.settings -> 'media' ->> 'source' = needed.source
      AND t.settings -> 'media' ->> 'source_field' IS NOT NULL
    ORDER BY t.type <> needed.name, t.type <> 'media_' || needed.name, t.type LIMIT 1;
    IF FOUND THEN
        RETURN chosen;
    END IF;
    candidate := needed.name;
    LOOP
        IF NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = candidate)
           AND NOT EXISTS (SELECT 1 FROM site_item_type s WHERE s.type = candidate) THEN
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

-- What only this file needs.
-- The uuids a stored `File` value holds, as `file_refs::uuid_values` reads it:
-- a uuid string, or an array of them; anything else names nothing. A uuid is
-- written as the kernel's parser reads it: 32 digits, hyphenated, hyphenated
-- after `urn:uuid:`, or hyphenated in braces.
CREATE FUNCTION pg_temp.held_uuids(v JSONB) RETURNS SETOF UUID
LANGUAGE sql IMMUTABLE AS $$
    SELECT DISTINCT (regexp_match(e.s,
        '([0-9a-f]{32}|[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12})\}?\s*$', 'i'))[1]::uuid
    FROM (SELECT x #>> '{}' AS s
          FROM jsonb_array_elements(CASE jsonb_typeof(v) WHEN 'array' THEN v
                                    ELSE jsonb_build_array(v) END) AS x
          WHERE jsonb_typeof(x) = 'string') e
    WHERE e.s ~* ('^\s*(?:[0-9a-f]{32}'
                  '|(?:urn:uuid:)?[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}'
                  '|\{[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\})\s*$')
$$;

-- The storage URIs embedded in the strings of a value, as
-- `file_refs::extract_file_references` finds them.
CREATE FUNCTION pg_temp.held_uris(v JSONB) RETURNS SETOF TEXT
LANGUAGE sql IMMUTABLE AS $$
    SELECT DISTINCT 'local://' || m.path[1]
    FROM jsonb_path_query(v, 'strict $.**') AS s
    CROSS JOIN LATERAL (
        SELECT regexp_matches(s #>> '{}', 'local://([A-Za-z0-9/_.~-]*)', 'g')
        UNION ALL
        SELECT regexp_matches(s #>> '{}', '/files/([A-Za-z0-9/_.~-]*)', 'g')
    ) AS m(path)
    WHERE jsonb_typeof(s) = 'string'
      AND m.path[1] <> '' AND left(m.path[1], 1) <> '/' AND strpos(m.path[1], '..') = 0
$$;

-- 1. The words. Only a type with a field for them has any; the file is the one
-- the media item shows now.
CREATE TEMPORARY TABLE alt_given ON COMMIT DROP AS
WITH media AS (
    SELECT i.id, i.fields, f.alt_text,
           CASE WHEN t.settings -> 'fields' @> '[{"field_name": "alt"}]' THEN 'alt'
                WHEN t.settings -> 'fields' @> '[{"field_name": "field_alt_text"}]' THEN 'field_alt_text'
           END AS field,
           t.settings -> 'fields' @> '[{"field_name": "decorative"}]' AS has_decorative
    FROM file_managed f
    JOIN item i ON i.id = f.media_id AND i.tenant_id = f.tenant_id AND i.kind = item_kind_code('media')
    JOIN item_type t ON t.type = i.type
    WHERE f.alt_text IS NOT NULL AND jsonb_typeof(i.fields) = 'object'
      AND f.id IN (SELECT * FROM pg_temp.held_uuids(
          i.fields -> (t.settings -> 'media' ->> 'source_field')))
)
SELECT DISTINCT ON (m.id) m.id, gen_random_uuid() AS revision,
       m.fields || CASE WHEN btrim(m.alt_text) <> ''
                        THEN jsonb_build_object(m.field, btrim(m.alt_text))
                        ELSE '{"decorative": true}'::jsonb END AS fields
FROM media m
WHERE m.field IS NOT NULL
  AND (btrim(m.alt_text) <> '' OR (m.alt_text = '' AND m.has_decorative))
  AND btrim(COALESCE(CASE jsonb_typeof(m.fields -> m.field)
          WHEN 'object' THEN m.fields -> m.field ->> 'value'
          ELSE m.fields ->> m.field END, '')) = ''
  AND COALESCE(m.fields ->> 'decorative', '') NOT IN ('true', '1')
ORDER BY m.id, btrim(m.alt_text) = '';

INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                           tenant_id, retention_days)
SELECT g.revision, i.id, i.author_id, i.title, i.status, g.fields,
       EXTRACT(EPOCH FROM now())::bigint, 'Alternative text moved from the file',
       i.tenant_id, i.retention_days
FROM alt_given g JOIN item i ON i.id = g.id;

UPDATE item i SET fields = g.fields, current_revision_id = g.revision,
                  changed = EXTRACT(EPOCH FROM now())::bigint
FROM alt_given g WHERE i.id = g.id;

-- 2. The files with no media item. One an item references is permanent,
-- whatever its row says.
CREATE TEMPORARY TABLE file_family ON COMMIT DROP AS
SELECT f.id AS file_id,
       CASE split_part(lower(btrim(f.filemime)), '/', 1)
           WHEN 'image' THEN 'image' WHEN 'video' THEN 'video' WHEN 'audio' THEN 'audio'
           ELSE 'document' END AS family
FROM file_managed f
WHERE f.media_id IS NULL
  AND (f.status = 1 OR EXISTS (SELECT 1 FROM file_reference r WHERE r.file_id = f.id));

CREATE TEMPORARY TABLE file_family_type ON COMMIT DROP AS
SELECT n.family, media_type_ensure(n.family) AS type
FROM (SELECT DISTINCT family FROM file_family ORDER BY family) n;

CREATE TEMPORARY TABLE file_given ON COMMIT DROP AS
SELECT f.id AS file_id, f.uri, f.tenant_id, f.created, f.changed,
       gen_random_uuid() AS id, gen_random_uuid() AS rev,
       COALESCE(NULLIF(btrim(f.filename), ''), 'file') AS title,
       -- The uploader, or the site's `system` account when the uploader is not
       -- an account of the site: an item's author must be.
       CASE WHEN f.owner_id = '00000000-0000-0000-0000-000000000000' OR u.tenant_id = f.tenant_id
            THEN f.owner_id ELSE s.id END AS author_id,
       CASE WHEN f.owner_id = '00000000-0000-0000-0000-000000000000' OR u.tenant_id = f.tenant_id
            THEN u.data_retention_days ELSE s.data_retention_days END AS retention_days,
       y.type,
       CASE WHEN n.family <> 'image' OR btrim(COALESCE(f.alt_text, '')) <> ''
            THEN 1 ELSE 0 END::smallint AS status,
       jsonb_strip_nulls(jsonb_build_object(
           t.settings -> 'media' ->> 'source_field', f.id::text,
           'mime', f.filemime,
           'filesize', f.filesize,
           'width', CASE WHEN n.family = 'image' THEN f.width END,
           'height', CASE WHEN n.family = 'image' THEN f.height END,
           'alt', CASE WHEN n.family = 'image' THEN NULLIF(btrim(f.alt_text), '') END,
           'decorative', CASE WHEN n.family = 'image' AND f.alt_text = '' THEN true END
       )) AS fields
FROM file_family n
JOIN file_managed f ON f.id = n.file_id
JOIN file_family_type y ON y.family = n.family
JOIN item_type t ON t.type = y.type
LEFT JOIN users u ON u.id = f.owner_id
LEFT JOIN users s ON s.tenant_id = f.tenant_id AND s.service_kind = 'system';

-- One statement: the item names its revision, and the revision its item.
WITH made AS (
    INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed,
                      promote, sticky, fields, stage_id, language, item_group_id, tenant_id,
                      retention_days)
    SELECT id, rev, type, title, author_id, status, created, changed, 0, 0, fields,
           '0193a5a0-0000-7000-8000-000000000001',
           COALESCE((SELECT l.id FROM language l WHERE l.is_default), 'en'), id, tenant_id,
           retention_days
    FROM file_given
)
INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                           tenant_id, retention_days)
SELECT rev, id, author_id, title, status, fields, changed, 'Moved from the files', tenant_id,
       retention_days
FROM file_given;

UPDATE file_managed f SET media_id = g.id, status = 1 FROM file_given g WHERE f.id = g.file_id;

-- Media are never in the search index.
DELETE FROM search_index_queue q
USING (SELECT id FROM file_given UNION ALL SELECT id FROM alt_given) g WHERE q.item_id = g.id;

-- 3. Who uses them: the items `file_reference` names, as their rows hold the
-- files, and every open stage revision, which it never named.
INSERT INTO item_reference (target_id, source_id, field, stage_id, source_live_published, tenant_id)
WITH held AS MATERIALIZED (
    SELECT i.id, i.type, i.tenant_id, i.stage_id,
           (i.stage_id = '0193a5a0-0000-7000-8000-000000000001' AND i.status = 1) AS published,
           i.fields
    FROM item i
    WHERE jsonb_typeof(i.fields) = 'object'
      AND i.id IN (SELECT r.item_id FROM file_reference r JOIN file_given g ON g.file_id = r.file_id)
    UNION ALL
    SELECT i.id, i.type, i.tenant_id, p.stage_id, FALSE, r.fields
    FROM stage_item_revision p
    JOIN item i ON i.id = p.item_id
    JOIN item_revision r ON r.id = p.revision_id
    WHERE jsonb_typeof(r.fields) = 'object' AND EXISTS (SELECT 1 FROM file_given)
), used AS (
    SELECT h.id, h.tenant_id, h.stage_id, h.published, d.def ->> 'field_name' AS field, g.id AS media
    FROM held h
    LEFT JOIN site_item_type s ON s.type = h.type AND s.tenant_id = h.tenant_id
         AND h.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
    LEFT JOIN item_type t ON t.type = h.type
    CROSS JOIN LATERAL (SELECT COALESCE(s.settings, t.settings) -> 'fields' AS list) l
    CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(l.list) = 'array' THEN l.list ELSE '[]'::jsonb END) AS d(def)
    CROSS JOIN LATERAL pg_temp.held_uuids(h.fields -> (d.def ->> 'field_name')) AS u(id)
    JOIN file_given g ON g.file_id = u.id AND g.tenant_id = h.tenant_id
    WHERE d.def -> 'field_type' = '"File"'::jsonb
    UNION ALL
    SELECT h.id, h.tenant_id, h.stage_id, h.published, e.key, g.id
    FROM held h
    CROSS JOIN LATERAL jsonb_each(h.fields) AS e(key, value)
    CROSS JOIN LATERAL pg_temp.held_uris(e.value) AS u(uri)
    JOIN file_given g ON g.uri = u.uri AND g.tenant_id = h.tenant_id
    WHERE h.fields::text ~ '/files/|local://' AND length(e.key) <= 64
)
SELECT u.media, u.id, u.field, u.stage_id, bool_or(u.published), u.tenant_id
FROM used u WHERE u.media <> u.id
GROUP BY u.media, u.id, u.field, u.stage_id, u.tenant_id
ON CONFLICT DO NOTHING;

DO $$
DECLARE
    wrong BIGINT;
BEGIN
    SELECT count(*) INTO wrong FROM file_managed f
    WHERE f.status = 1 AND NOT EXISTS (
        SELECT 1 FROM item i WHERE i.id = f.media_id AND i.tenant_id = f.tenant_id);
    IF wrong > 0 THEN
        RAISE EXCEPTION '% permanent file(s) have no media item of their site', wrong;
    END IF;
END
$$;

-- `stage_retire_item_copies` (20261224000102), kept so one stage can be
-- converted again, moved a copy's `file_reference` rows to the original. It
-- moves its reference index rows instead, which name the files' media items;
-- nothing else in it changes.
CREATE OR REPLACE FUNCTION stage_retire_item_copies(p_stage UUID DEFAULT NULL)
RETURNS JSONB AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    c RECORD;
    original UUID;
    base UUID;
    new_revision UUID;
    copy_paths TEXT[];
    original_path TEXT;
    n_copies INT := 0;
    n_comments INT := 0;
    n_files INT := 0;
    n_aliases INT := 0;
    n_links INT := 0;
    n_translations INT := 0;
    moved INT;
BEGIN
    FOR c IN
        SELECT i.id, i.stage_id, i.item_group_id, i.created, i.changed, i.title, i.status,
               i.fields, i.author_id, i.tenant_id,
               r.title AS r_title, r.status AS r_status, r.fields AS r_fields,
               r.author_id AS r_author, r.created AS r_created, r.log AS r_log,
               r.moderation_state AS r_state
        FROM item i
        LEFT JOIN item_revision r ON r.id = i.current_revision_id
        WHERE i.stage_id <> live
          AND (p_stage IS NULL OR i.stage_id = p_stage)
          AND EXISTS (SELECT 1 FROM item o WHERE o.item_group_id = i.item_group_id
                      AND o.stage_id = live AND o.id <> i.id)
        ORDER BY i.changed, i.id
    LOOP
        SELECT o.id INTO original FROM item o
        WHERE o.item_group_id = c.item_group_id AND o.stage_id = live AND o.id <> c.id
        ORDER BY (o.id = c.item_group_id) DESC, o.created, o.id
        LIMIT 1;

        SELECT r.id INTO base FROM item o
        JOIN item_revision r ON r.id = o.current_revision_id
        WHERE o.id = original AND r.created <= c.created;
        IF base IS NULL THEN
            SELECT r.id INTO base FROM item_revision r
            WHERE r.item_id = original AND r.stage_id IS NULL AND r.created <= c.created
            ORDER BY r.created DESC, r.id DESC
            LIMIT 1;
        END IF;

        new_revision := gen_random_uuid();
        INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created,
                                   log, moderation_state, tenant_id, stage_id)
        SELECT new_revision, original, COALESCE(c.r_author, c.author_id),
               COALESCE(c.r_title, c.title), COALESCE(c.r_status, c.status),
               COALESCE(c.r_fields, c.fields), COALESCE(c.r_created, c.changed),
               COALESCE(c.r_log, 'Converted from a stage copy (B441)'), c.r_state,
               o.tenant_id, c.stage_id
        FROM item o WHERE o.id = original;

        INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id,
                                         staged_by, staged_at)
        VALUES (c.stage_id, original, new_revision, base, COALESCE(c.r_author, c.author_id),
                c.created)
        ON CONFLICT (stage_id, item_id) DO UPDATE
            SET revision_id = EXCLUDED.revision_id;

        copy_paths := ARRAY[
            '/item/' || c.id::text,
            '/item/' || upper(c.id::text),
            '/item/' || replace(c.id::text, '-', ''),
            '/item/' || upper(replace(c.id::text, '-', ''))
        ];
        original_path := '/item/' || original::text;

        UPDATE url_alias SET source = original_path
        WHERE stage_id = c.stage_id AND source = ANY(copy_paths);
        GET DIAGNOSTICS moved = ROW_COUNT;
        n_aliases := n_aliases + moved;

        UPDATE menu_link SET path = original_path
        WHERE stage_id = c.stage_id AND path = ANY(copy_paths);
        GET DIAGNOSTICS moved = ROW_COUNT;
        n_links := n_links + moved;

        UPDATE comment SET item_id = original WHERE item_id = c.id;
        GET DIAGNOSTICS moved = ROW_COUNT;
        n_comments := n_comments + moved;

        INSERT INTO item_reference (target_id, source_id, field, stage_id,
                                    source_live_published, tenant_id)
        SELECT target_id, original, field, stage_id, FALSE, tenant_id
        FROM item_reference WHERE source_id = c.id AND stage_id = c.stage_id
        ON CONFLICT DO NOTHING;
        GET DIAGNOSTICS moved = ROW_COUNT;
        n_files := n_files + moved;

        -- A copy's translations are kept aside (see above), then go with
        -- the copy. The table is the translation plugin's, so it may not
        -- exist.
        IF to_regclass('item_translation') IS NOT NULL THEN
            EXECUTE 'INSERT INTO stage_retired_copy_translation '
                    '(copy_id, original_id, stage_id, language, title, fields, created, changed) '
                    'SELECT item_id, $2, $3, language, title, fields, created, changed '
                    'FROM item_translation WHERE item_id = $1 '
                    'ON CONFLICT (copy_id, language) DO NOTHING'
                USING c.id, original, c.stage_id;
            GET DIAGNOSTICS moved = ROW_COUNT;
            n_translations := n_translations + moved;
            EXECUTE 'DELETE FROM item_translation WHERE item_id = $1' USING c.id;
        END IF;

        DELETE FROM stage_deletion
        WHERE entity_type = 'item' AND stage_id = c.stage_id
          AND right(regexp_replace(lower(entity_id), '[^0-9a-f]', '', 'g'), 32)
              = replace(c.id::text, '-', '');
        DELETE FROM item WHERE id = c.id;
        n_copies := n_copies + 1;
    END LOOP;

    RETURN jsonb_build_object(
        'copies', n_copies,
        'comments_moved', n_comments,
        'file_references_moved', n_files,
        'aliases_repointed', n_aliases,
        'menu_links_repointed', n_links,
        'translations_kept_aside', n_translations
    );
END;
$$ LANGUAGE plpgsql;

-- 4. The old places.
DROP TABLE file_reference;
ALTER TABLE file_managed DROP COLUMN alt_text;

DROP FUNCTION pg_temp.held_uris(JSONB);
DROP FUNCTION pg_temp.held_uuids(JSONB);
