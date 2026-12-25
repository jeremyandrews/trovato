-- Files move into media, 1 of 3: the targets and the procedure (BG15 part 5).
--
-- After the three files every permanent file of every site belongs to exactly
-- one media item (`file_managed.media_id`). This file prepares it, in one
-- transaction; `..._files_into_media_move.sql` runs the procedure in batches;
-- `..._files_into_media_checks.sql` checks the counts, fails the upgrade on a
-- mismatch, and removes what only the move needed.
--
-- What this file does:
--
--   1. The media types the files need. `image`, `document`, `video` and
--      `audio` as `trovato_media` defines them, when the database holds a
--      permanent file and lacks the type (a site upgrading from before the
--      types, or without the plugin). A site that uses one of the names for a
--      type of its own keeps it: the media type is then `media_<name>`.
--   2. `trovato_media`'s old content type `media` becomes a media type in
--      place: kind `media`, source `file` (any MIME type) on its `field_file`,
--      its field names kept, a `decorative` field, the two system fields the
--      source writes, and the published image rule on `field_alt_text`.
--   3. The media permissions take their new names on every role holding an
--      old one (`view media content` opened only the public grid and becomes
--      nothing), and the roles that could upload, manage files or own a site
--      are granted what they could do before.
--   4. The `media_browser` gather and its `/media` alias go. A site's own
--      gather over the `media` type lists kind `media` from now on.
--   5. The procedure, and the counts the checks compare.
--
-- **Two checks are lifted, for this move only.** An item type with items may
-- not change its kind (`item_type_keep_kind`), nor an item its kind
-- (`item_set_kind`), because an item's kind decides who may read it. The old
-- `media` items must change theirs in place: their revisions are immutable and
-- their ids are referenced, so they cannot be copied. Both functions are
-- replaced here by the same ones letting a change through while the session
-- setting `trovato.media_move` is `on`. The move sets it for its own
-- transactions only (`set_config(..., true)`), and the third file puts the
-- original functions back, so nothing after the upgrade can use the setting.
--
-- Incompatible, with planned downtime (`UPGRADING.md`): the previous release
-- would keep making `media` content items and files with no media item, so its
-- binary refuses to become ready on this schema.

CREATE OR REPLACE FUNCTION item_set_kind() RETURNS trigger AS $$
DECLARE
    type_kind SMALLINT;
BEGIN
    SELECT item_kind_code(kind) INTO type_kind FROM item_type WHERE type = NEW.type FOR SHARE;
    NEW.kind := COALESCE(type_kind, 0);
    IF TG_OP = 'UPDATE' AND NEW.kind IS DISTINCT FROM OLD.kind
       AND current_setting('trovato.media_move', true) IS DISTINCT FROM 'on' THEN
        RAISE EXCEPTION 'cannot change the type of item % from % to %: their kinds differ (% and %)',
            OLD.id, OLD.type, NEW.type, OLD.kind, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_set_kind';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION item_type_keep_kind() RETURNS trigger AS $$
BEGIN
    IF NEW.kind IS DISTINCT FROM OLD.kind
       AND current_setting('trovato.media_move', true) IS DISTINCT FROM 'on'
       AND EXISTS (SELECT 1 FROM item WHERE type = OLD.type) THEN
        RAISE EXCEPTION 'cannot change the kind of item type % from % to %: it has items',
            OLD.type, OLD.kind, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_type_keep_kind';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- 1. The media types. `files_into_media_type` says which type takes the files
-- of each family; the third file drops it.
CREATE TABLE files_into_media_type (
    family       TEXT PRIMARY KEY,
    type         TEXT NOT NULL,
    source_field TEXT NOT NULL
);

DO $$
DECLARE
    needed RECORD;
    candidate TEXT;
    found_field TEXT;
    chosen TEXT;
BEGIN
    IF NOT EXISTS (SELECT 1 FROM file_managed WHERE status = 1 AND media_id IS NULL) THEN
        RETURN;
    END IF;
    FOR needed IN
        SELECT * FROM (VALUES
            ('image', 'Image', 'An image, with its alternative text.', 'image',
             ARRAY['file', 'alt', 'decorative', 'caption', 'credit', 'licence', 'width', 'height', 'mime', 'filesize']),
            ('document', 'Document', 'A file to download: a PDF, a spreadsheet, an archive.', 'file',
             ARRAY['file', 'description', 'credit', 'licence', 'mime', 'filesize']),
            ('video', 'Video', 'A video file.', 'video_file',
             ARRAY['file', 'caption', 'credit', 'licence', 'transcript', 'mime', 'filesize']),
            ('audio', 'Audio', 'An audio file.', 'audio_file',
             ARRAY['file', 'caption', 'credit', 'licence', 'transcript', 'mime', 'filesize'])
        ) AS t(family, label, description, source, fields)
    LOOP
        chosen := NULL;
        FOREACH candidate IN ARRAY ARRAY[needed.family, 'media_' || needed.family] LOOP
            SELECT t.settings -> 'media' ->> 'source_field' INTO found_field
            FROM item_type t
            WHERE t.type = candidate AND t.kind = 'media'
              AND t.settings -> 'media' ->> 'source' = needed.source
              AND t.settings -> 'media' ->> 'source_field' IS NOT NULL;
            IF FOUND THEN
                chosen := candidate;
                EXIT;
            END IF;
            CONTINUE WHEN EXISTS (SELECT 1 FROM item_type t WHERE t.type = candidate)
                       OR EXISTS (SELECT 1 FROM site_item_type s WHERE s.type = candidate);
            INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind)
            SELECT candidate,
                   needed.label || CASE WHEN candidate = needed.family THEN '' ELSE ' (media)' END,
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
                   ) || CASE WHEN needed.family = 'image' THEN
                       '{"rules": [{"required_when": {"field": "alt", "when": [
                            {"field": "decorative", "equals": ""},
                            {"field": "status", "equals": "1"}]}}]}'::jsonb
                       ELSE '{}'::jsonb END,
                   'media';
            chosen := candidate;
            found_field := 'file';
            EXIT;
        END LOOP;
        IF chosen IS NULL THEN
            RAISE EXCEPTION 'the files move needs a media type for % files, and both names it may take (% and media_%) are types of another kind: rename or delete one, then upgrade again',
                needed.family, needed.family, needed.family;
        END IF;
        INSERT INTO files_into_media_type VALUES (needed.family, chosen, found_field);
        IF chosen <> needed.family THEN
            RAISE WARNING 'the name % is a type of another kind on this network, so its files become media of type %',
                needed.family, chosen;
        END IF;
    END LOOP;
END
$$;

-- 2. The old `media` content type, when it is the plugin's: a type of that
-- name a site made itself is its own content and is left alone.
SELECT set_config('trovato.media_move', 'on', true);

UPDATE item_type t
SET kind = 'media',
    settings = t.settings
        || '{"media": {"source": "file", "source_field": "field_file"}}'::jsonb
        || jsonb_build_object(
            'fields', (t.settings -> 'fields') || COALESCE((
                SELECT jsonb_agg(added.def ORDER BY added.ord)
                FROM (VALUES
                    (1, '{"field_name": "decorative", "field_type": "Boolean", "label": "Decorative", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
                    (2, '{"field_name": "mime", "field_type": {"Text": {"max_length": 255}}, "label": "MIME type", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb),
                    (3, '{"field_name": "filesize", "field_type": "Integer", "label": "File size", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb)
                ) AS added(ord, def)
                WHERE NOT EXISTS (
                    SELECT 1 FROM jsonb_array_elements(t.settings -> 'fields') AS have(def)
                    WHERE have.def ->> 'field_name' = added.def ->> 'field_name')
            ), '[]'::jsonb),
            'rules', CASE WHEN jsonb_typeof(t.settings -> 'rules') = 'array'
                          THEN t.settings -> 'rules' ELSE '[]'::jsonb END
                || '[{"required_when": {"field": "field_alt_text", "when": [
                        {"field": "decorative", "equals": ""},
                        {"field": "status", "equals": "1"}]}}]'::jsonb)
WHERE t.type = 'media' AND t.kind = 'content' AND t.plugin = 'trovato_media'
  AND jsonb_typeof(t.settings -> 'fields') = 'array'
  AND t.settings -> 'fields' @> '[{"field_name": "field_file", "field_type": "File"}]'::jsonb;

SELECT set_config('trovato.media_move', 'off', true);

-- 3. The permissions. A role keeps the old names where a content type `media`
-- of a site's own remains: there they are that type's own permissions.
CREATE TEMPORARY TABLE files_into_media_role ON COMMIT DROP AS
SELECT r.id FROM roles r
WHERE NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = 'media' AND t.kind = 'content')
  AND NOT EXISTS (SELECT 1 FROM site_item_type s WHERE s.type = 'media' AND s.tenant_id = r.tenant_id);

-- The roles that may create or edit content (the selection of
-- `20261231000400_grant_use_page_builder.sql`, over the content types and the
-- site's own, which count for that site's roles only): read before the rename, so
-- an old media permission is not one.
CREATE TEMPORARY TABLE files_into_media_writer ON COMMIT DROP AS
SELECT DISTINCT p.role_id AS id FROM role_permissions p JOIN roles r ON r.id = p.role_id
WHERE (p.permission NOT IN ('create media content', 'edit media content')
       OR EXISTS (SELECT 1 FROM item_type t WHERE t.type = 'media' AND t.kind = 'content'))
  AND (p.permission IN ('create content', 'edit own content', 'edit any content')
       OR p.permission LIKE 'create % content'
       OR p.permission LIKE 'edit % content'
       OR EXISTS (
           SELECT 1 FROM (SELECT type FROM item_type WHERE kind = 'content'
                          UNION ALL
                          SELECT s.type FROM site_item_type s WHERE s.tenant_id = r.tenant_id) AS t
           WHERE p.permission IN ('edit own ' || t.type, 'edit any ' || t.type)));

INSERT INTO role_permissions (role_id, permission)
SELECT p.role_id, renamed.new
FROM role_permissions p
JOIN files_into_media_role r ON r.id = p.role_id
JOIN (VALUES
    ('create media content', 'create media'),
    ('edit media content', 'edit any media'),
    ('delete media content', 'delete any media')
) AS renamed(old, new) ON renamed.old = p.permission
ON CONFLICT DO NOTHING;

DELETE FROM role_permissions p USING files_into_media_role r
WHERE r.id = p.role_id
  AND p.permission IN ('view media content', 'create media content',
                       'edit media content', 'delete media content');

-- Nobody loses what they could do with files. A holder of `access files` sees
-- every file and uploads; a writer uploads; a site's owner runs its media.
INSERT INTO role_permissions (role_id, permission)
SELECT p.role_id, granted.permission
FROM role_permissions p
CROSS JOIN (VALUES ('access media overview'), ('create media'),
                   ('edit own media'), ('delete own media')) AS granted(permission)
WHERE p.permission = 'access files'
UNION
SELECT w.id, granted.permission
FROM files_into_media_writer w
CROSS JOIN (VALUES ('create media'), ('edit own media')) AS granted(permission)
UNION
SELECT r.id, granted.permission
FROM roles r
CROSS JOIN (VALUES ('edit any media'), ('delete any media'), ('administer media')) AS granted(permission)
WHERE r.tenant_id IS NOT NULL AND r.machine_name = 'owner'
ON CONFLICT DO NOTHING;

-- 4. The public grid.
DELETE FROM gather_query WHERE query_id = 'media_browser';
DELETE FROM url_alias WHERE alias = '/media' AND source = '/gather/media_browser';

UPDATE gather_query g
SET definition = jsonb_set(g.definition, '{kinds}', '["media"]'::jsonb)
WHERE g.definition ->> 'item_type' = 'media'
  AND COALESCE(g.definition ->> 'base_table', 'item') = 'item'
  AND NOT g.definition ? 'kinds'
  AND EXISTS (SELECT 1 FROM item_type t WHERE t.type = 'media' AND t.kind = 'media');

-- 5. What the checks compare.
CREATE TABLE files_into_media_count (what TEXT PRIMARY KEY, n BIGINT NOT NULL);
INSERT INTO files_into_media_count
SELECT 'permanent files', count(*) FROM file_managed WHERE status = 1
UNION ALL
SELECT 'media items', count(*) FROM item i JOIN item_type t ON t.type = i.type WHERE t.kind = 'media'
UNION ALL
SELECT 'media revisions', count(*) FROM item_revision r
JOIN item i ON i.id = r.item_id JOIN item_type t ON t.type = i.type WHERE t.kind = 'media'
UNION ALL
SELECT 'media items made', 0;

-- The media items made for a file an old `media` item holds, which gives way to
-- it as the file's owner, and the revisions each has.
CREATE TABLE files_into_media_spare (id UUID PRIMARY KEY, revisions BIGINT NOT NULL);

-- The uuids a stored `File` value holds, as `file_refs::uuid_values` reads it:
-- a uuid string, or an array of them; anything else names nothing. A uuid is
-- written as the kernel's parser reads it: 32 digits, hyphenated, hyphenated
-- after `urn:uuid:`, or hyphenated in braces.
CREATE FUNCTION files_into_media_uuids(v JSONB) RETURNS SETOF UUID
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

-- The ids a stored reference value holds, as `references::ids_in` reads it:
-- strings, `{"target_id": ...}` or `{"value": ...}`, and lists of those.
CREATE FUNCTION files_into_media_ids(v JSONB) RETURNS SETOF UUID
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    e JSONB;
BEGIN
    CASE COALESCE(jsonb_typeof(v), 'null')
        WHEN 'string' THEN
            RETURN QUERY SELECT * FROM files_into_media_uuids(v);
        WHEN 'array' THEN
            FOR e IN SELECT * FROM jsonb_array_elements(v) LOOP
                RETURN QUERY SELECT * FROM files_into_media_ids(e);
            END LOOP;
        WHEN 'object' THEN
            RETURN QUERY SELECT * FROM files_into_media_ids(
                CASE WHEN v ? 'target_id' THEN v -> 'target_id' ELSE v -> 'value' END);
        ELSE NULL;
    END CASE;
END;
$$;

-- The storage URIs embedded in the strings of a value, as
-- `file_refs::extract_file_references` finds them.
CREATE FUNCTION files_into_media_uris(v JSONB) RETURNS SETOF TEXT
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

-- The move. Each step walks its rows by keyset, `batch` at a time, and commits
-- after each batch. No position is kept: an interrupted move, started again,
-- walks each step from its first row and changes only what is not done.
CREATE PROCEDURE files_into_media(batch INT)
LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    network CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    media_code SMALLINT := item_kind_code('media');
    site_language TEXT := COALESCE((SELECT id FROM language WHERE is_default), 'en');
    after UUID;
    last UUID;
    moved BIGINT;
    from_item UUID;
    from_rev UUID;
    to_item UUID;
    to_rev UUID;
BEGIN
    -- The items of the converted type: their kind, and what only content has.
    -- Media are not searched and are in no tag's listing.
    after := '00000000-0000-0000-0000-000000000000';
    LOOP
        SELECT b.id INTO last FROM (
            SELECT i.id FROM item i WHERE i.id > after ORDER BY i.id LIMIT batch
        ) b ORDER BY b.id DESC LIMIT 1;
        EXIT WHEN last IS NULL;
        PERFORM set_config('trovato.media_move', 'on', true);
        WITH chosen AS (
            SELECT i.id FROM item i
            WHERE i.id > after AND i.id <= last AND i.kind <> media_code
              AND i.type IN (SELECT t.type FROM item_type t WHERE t.kind = 'media')
            FOR UPDATE
        ), untagged AS (
            DELETE FROM item_tag_index x USING chosen c WHERE x.item_id = c.id RETURNING x.tag_id
        ), recounted AS (
            UPDATE item_aggregate a SET value = a.value - n.gone
            FROM (SELECT tag_id::text AS key, count(*) AS gone FROM untagged GROUP BY tag_id) n
            WHERE a.name = 'tagged' AND a.scope = 'published' AND a.key = n.key
        )
        UPDATE item i SET kind = media_code, search_vector = ''::tsvector
        FROM chosen c WHERE i.id = c.id;
        PERFORM set_config('trovato.media_move', 'off', true);
        COMMIT;
        after := last;
    END LOOP;

    -- A media item owns the files of its source field: what it holds now
    -- first. A file two media items hold is the lower id's. The files the
    -- release before this gave a media item when an old `media` item was saved
    -- go to the `media` item, which has the words and the history: the one
    -- made for the file gives way when nobody touched it (unpublished, one
    -- revision, no setting of a site names it).
    after := '00000000-0000-0000-0000-000000000000';
    LOOP
        SELECT b.id INTO last FROM (
            SELECT i.id FROM item i WHERE i.id > after ORDER BY i.id LIMIT batch
        ) b ORDER BY b.id DESC LIMIT 1;
        EXIT WHEN last IS NULL;
        WITH own AS (
            SELECT DISTINCT ON (u.id) u.id AS file_id, i.id AS item_id, i.type
            FROM item i
            JOIN item_type t ON t.type = i.type
            CROSS JOIN LATERAL files_into_media_uuids(
                i.fields -> (t.settings -> 'media' ->> 'source_field')) AS u(id)
            JOIN file_managed held ON held.id = u.id AND held.tenant_id = i.tenant_id
            WHERE i.kind = media_code AND i.id > after AND i.id <= last
            ORDER BY u.id, i.id
        ), target AS (
            SELECT f.id, own.item_id, spare.id AS spare, spare.revisions
            FROM own
            JOIN file_managed f ON f.id = own.file_id AND f.status = 1
            LEFT JOIN LATERAL (
                SELECT a.id, (SELECT count(*) FROM item_revision r WHERE r.item_id = a.id) AS revisions
                FROM item a JOIN item_type t ON t.type = a.type
                WHERE own.type = 'media' AND a.type <> 'media' AND a.id = f.media_id
                  AND a.kind = media_code AND a.status = 0
                  AND a.fields ->> (t.settings -> 'media' ->> 'source_field') = f.id::text
                  AND NOT EXISTS (SELECT 1 FROM site_config c
                                  WHERE c.tenant_id = a.tenant_id
                                    AND strpos(c.value::text, a.id::text) > 0)
            ) spare ON spare.revisions <= 1
            WHERE f.media_id IS NULL OR spare.id IS NOT NULL
        ), given_up AS (
            INSERT INTO files_into_media_spare
            SELECT spare, revisions FROM target WHERE spare IS NOT NULL
            ON CONFLICT DO NOTHING
        )
        UPDATE file_managed f SET media_id = target.item_id FROM target WHERE f.id = target.id;
        COMMIT;
        after := last;
    END LOOP;

    -- Then what its earlier and staged revisions held, `batch` revisions at a
    -- time, however many one item has.
    after := '00000000-0000-0000-0000-000000000000';
    LOOP
        SELECT b.id INTO last FROM (
            SELECT i.id FROM item i WHERE i.id > after ORDER BY i.id LIMIT batch
        ) b ORDER BY b.id DESC LIMIT 1;
        EXIT WHEN last IS NULL;
        from_item := after;
        from_rev := '00000000-0000-0000-0000-000000000000';
        LOOP
            SELECT b.item_id, b.id INTO to_item, to_rev FROM (
                SELECT r.item_id, r.id FROM item_revision r
                JOIN item i ON i.id = r.item_id AND i.kind = media_code
                WHERE r.item_id > after AND r.item_id <= last
                  AND (r.item_id, r.id) > (from_item, from_rev)
                ORDER BY r.item_id, r.id LIMIT batch
            ) b ORDER BY b.item_id DESC, b.id DESC LIMIT 1;
            EXIT WHEN to_item IS NULL;
            UPDATE file_managed f SET media_id = own.item_id
            FROM (
                SELECT DISTINCT ON (u.id) u.id AS file_id, i.id AS item_id
                FROM item_revision r
                JOIN item i ON i.id = r.item_id AND i.kind = media_code
                JOIN item_type t ON t.type = i.type
                CROSS JOIN LATERAL files_into_media_uuids(
                    r.fields -> (t.settings -> 'media' ->> 'source_field')) AS u(id)
                JOIN file_managed held ON held.id = u.id AND held.tenant_id = i.tenant_id
                WHERE r.item_id > after AND r.item_id <= last
                  AND (r.item_id, r.id) > (from_item, from_rev)
                  AND (r.item_id, r.id) <= (to_item, to_rev)
                ORDER BY u.id, i.id
            ) own
            WHERE f.id = own.file_id AND f.status = 1 AND f.media_id IS NULL;
            COMMIT;
            from_item := to_item;
            from_rev := to_rev;
        END LOOP;
        after := last;
    END LOOP;

    -- Every other permanent file gets a media item of its own, with one
    -- revision and the file's owner, as `content::media::adopt_files` makes
    -- one; and its `file_reference` row when an item uses the file already. A
    -- file no item references is served to its uploader alone, and one more
    -- row would take that from them until serving reads `media_id`. The author is the uploader, or
    -- the site's `system` account when the uploader is not an account of the
    -- site (an item's author must be). The search queue's rows for them go:
    -- media are never in the index.
    after := '00000000-0000-0000-0000-000000000000';
    LOOP
        SELECT b.id INTO last FROM (
            SELECT f.id FROM file_managed f
            WHERE f.status = 1 AND f.media_id IS NULL AND f.id > after
            ORDER BY f.id LIMIT batch) b ORDER BY b.id DESC LIMIT 1;
        EXIT WHEN last IS NULL;
        WITH src AS (
            SELECT f.id AS file_id, f.tenant_id, f.created, f.changed,
                   gen_random_uuid() AS id, gen_random_uuid() AS rev,
                   COALESCE(NULLIF(btrim(f.filename), ''), 'file') AS title,
                   CASE WHEN f.owner_id = '00000000-0000-0000-0000-000000000000'
                             OR u.tenant_id = f.tenant_id
                        THEN f.owner_id ELSE s.id END AS author_id,
                   CASE WHEN f.owner_id = '00000000-0000-0000-0000-000000000000'
                             OR u.tenant_id = f.tenant_id
                        THEN u.data_retention_days ELSE s.data_retention_days END AS retention_days,
                   m.type,
                   CASE WHEN m.family <> 'image' OR btrim(COALESCE(f.alt_text, '')) <> ''
                        THEN 1 ELSE 0 END::smallint AS status,
                   jsonb_strip_nulls(jsonb_build_object(
                       m.source_field, f.id::text,
                       'mime', f.filemime,
                       'filesize', f.filesize,
                       'width', CASE WHEN m.family = 'image' THEN f.width END,
                       'height', CASE WHEN m.family = 'image' THEN f.height END,
                       'alt', CASE WHEN m.family = 'image' THEN NULLIF(btrim(f.alt_text), '') END,
                       'decorative', CASE WHEN m.family = 'image' AND f.alt_text = '' THEN true END
                   )) AS fields
            FROM file_managed f
            JOIN files_into_media_type m ON m.family = CASE split_part(lower(btrim(f.filemime)), '/', 1)
                WHEN 'image' THEN 'image' WHEN 'video' THEN 'video' WHEN 'audio' THEN 'audio'
                ELSE 'document' END
            LEFT JOIN users u ON u.id = f.owner_id
            LEFT JOIN users s ON s.tenant_id = f.tenant_id AND s.service_kind = 'system'
            WHERE f.status = 1 AND f.media_id IS NULL AND f.id > after AND f.id <= last
        ), made AS (
            INSERT INTO item (id, current_revision_id, type, title, author_id, status, created,
                              changed, promote, sticky, fields, stage_id, language, item_group_id,
                              tenant_id, retention_days)
            SELECT id, rev, type, title, author_id, status, created, changed, 0, 0, fields, live,
                   site_language, id, tenant_id, retention_days
            FROM src
        ), revised AS (
            INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                                       tenant_id, retention_days)
            SELECT rev, id, author_id, title, status, fields, changed, 'Moved from the files',
                   tenant_id, retention_days
            FROM src
        ), referenced AS (
            INSERT INTO file_reference (file_id, item_id, tenant_id)
            SELECT file_id, id, tenant_id FROM src
            WHERE EXISTS (SELECT 1 FROM file_reference r WHERE r.file_id = src.file_id)
            ON CONFLICT DO NOTHING
        )
        UPDATE file_managed f SET media_id = src.id FROM src WHERE f.id = src.file_id;
        GET DIAGNOSTICS moved = ROW_COUNT;
        UPDATE files_into_media_count SET n = n + moved WHERE what = 'media items made';
        DELETE FROM search_index_queue q USING file_managed f
        WHERE f.id > after AND f.id <= last AND q.item_id = f.media_id
          AND EXISTS (SELECT 1 FROM item i JOIN files_into_media_type m ON m.type = i.type
                      WHERE i.id = f.media_id);
        COMMIT;
        after := last;
    END LOOP;

    -- The reference index, for every item: what its row holds, and what each
    -- open stage revision holds, as `trovato references rebuild` writes it,
    -- so an operator who never ran that needs not run it now. Rows nothing
    -- holds any more go: a row is what lets a reader see a media item.
    after := '00000000-0000-0000-0000-000000000000';
    LOOP
        SELECT b.id INTO last FROM (
            SELECT i.id FROM item i WHERE i.id > after ORDER BY i.id LIMIT batch
        ) b ORDER BY b.id DESC LIMIT 1;
        EXIT WHEN last IS NULL;
        WITH held AS MATERIALIZED (
            SELECT i.id, i.type, i.tenant_id, i.stage_id,
                   (i.stage_id = live AND i.status = 1) AS published, i.fields
            FROM item i
            WHERE i.id > after AND i.id <= last AND jsonb_typeof(i.fields) = 'object'
            UNION ALL
            SELECT i.id, i.type, i.tenant_id, p.stage_id, FALSE, r.fields
            FROM item i
            JOIN stage_item_revision p ON p.item_id = i.id
            JOIN item_revision r ON r.id = p.revision_id
            WHERE i.id > after AND i.id <= last AND jsonb_typeof(r.fields) = 'object'
        ), defined AS MATERIALIZED (
            SELECT h.id, h.tenant_id, h.stage_id, h.published,
                   d.def ->> 'field_name' AS field, d.def -> 'field_type' AS field_type,
                   h.fields -> (d.def ->> 'field_name') AS value
            FROM held h
            LEFT JOIN site_item_type s
                   ON s.type = h.type AND s.tenant_id = h.tenant_id AND h.tenant_id <> network
            LEFT JOIN item_type t ON t.type = h.type
            CROSS JOIN LATERAL (
                SELECT COALESCE(s.settings, t.settings) -> 'fields' AS list) l
            CROSS JOIN LATERAL jsonb_array_elements(
                CASE WHEN jsonb_typeof(l.list) = 'array' THEN l.list ELSE '[]'::jsonb END) AS d(def)
            WHERE (d.def -> 'field_type' = '"File"'::jsonb
                   OR (jsonb_typeof(d.def -> 'field_type') = 'object'
                       AND d.def -> 'field_type' ? 'RecordReference'))
              AND h.fields ? (d.def ->> 'field_name')
        ), wanted AS (
            SELECT d.id, d.tenant_id, d.stage_id, d.published, d.field, f.media_id AS target_id
            FROM defined d
            CROSS JOIN LATERAL files_into_media_uuids(d.value) AS u(id)
            JOIN file_managed f ON f.id = u.id AND f.tenant_id = d.tenant_id
            WHERE d.field_type = '"File"'::jsonb
            UNION ALL
            SELECT d.id, d.tenant_id, d.stage_id, d.published, d.field, u.id
            FROM defined d
            CROSS JOIN LATERAL files_into_media_ids(d.value) AS u(id)
            WHERE d.field_type <> '"File"'::jsonb
            UNION ALL
            SELECT h.id, h.tenant_id, h.stage_id, h.published, e.key, f.media_id
            FROM held h
            CROSS JOIN LATERAL jsonb_each(h.fields) AS e(key, value)
            CROSS JOIN LATERAL files_into_media_uris(e.value) AS u(uri)
            JOIN file_managed f ON f.uri = u.uri AND f.tenant_id = h.tenant_id
            WHERE h.fields::text ~ '/files/|local://' AND length(e.key) <= 64
        ), rows AS MATERIALIZED (
            SELECT w.target_id, w.id AS source_id, w.field, w.stage_id,
                   bool_or(w.published) AS published, w.tenant_id
            FROM wanted w
            JOIN item target ON target.id = w.target_id AND target.tenant_id = w.tenant_id
            WHERE w.target_id <> w.id
            GROUP BY w.target_id, w.id, w.field, w.stage_id, w.tenant_id
        ), gone AS (
            DELETE FROM item_reference r
            WHERE r.source_id > after AND r.source_id <= last
              AND NOT EXISTS (SELECT 1 FROM rows w
                              WHERE w.target_id = r.target_id AND w.source_id = r.source_id
                                AND w.field = r.field AND w.stage_id = r.stage_id)
        )
        INSERT INTO item_reference (target_id, source_id, field, stage_id,
                                    source_live_published, tenant_id)
        SELECT target_id, source_id, field, stage_id, published, tenant_id FROM rows
        ON CONFLICT (target_id, source_id, field, stage_id) DO UPDATE
            SET source_live_published = EXCLUDED.source_live_published
            WHERE item_reference.source_live_published
                  IS DISTINCT FROM EXCLUDED.source_live_published;

        -- A file is served by the content that references it, and a media item
        -- vouches for none. The old `media` items did, as content: the content
        -- using one now references its file too, so a page keeps its picture.
        -- Only where the media item was open to every reader: published, on
        -- Live and in no group.
        INSERT INTO file_reference (file_id, item_id, tenant_id)
        SELECT DISTINCT held.file_id, s.id, s.tenant_id
        FROM item s
        JOIN item_reference r ON r.source_id = s.id AND r.stage_id = s.stage_id
                             AND r.tenant_id = s.tenant_id
        JOIN item m ON m.id = r.target_id AND m.tenant_id = s.tenant_id
        JOIN file_reference held ON held.item_id = m.id AND held.tenant_id = m.tenant_id
        WHERE s.id > after AND s.id <= last AND s.kind = 0
          AND m.type = 'media' AND m.kind = media_code AND m.status = 1 AND m.stage_id = live
          AND NOT EXISTS (SELECT 1 FROM group_relationship g
                          WHERE g.target_type = 'item' AND g.target_id = m.id AND g.kind = 'content')
        ON CONFLICT DO NOTHING;
        COMMIT;
        after := last;
    END LOOP;

    -- The media items that gave way, now that every use of their files names the
    -- `media` item: gone, unless an item names one itself.
    LOOP
        DELETE FROM item a USING (
            SELECT s.id FROM files_into_media_spare s JOIN item i ON i.id = s.id
            WHERE NOT EXISTS (SELECT 1 FROM item_reference r WHERE r.target_id = s.id)
            LIMIT batch) gone
        WHERE a.id = gone.id;
        GET DIAGNOSTICS moved = ROW_COUNT;
        COMMIT;
        EXIT WHEN moved = 0;
    END LOOP;
END;
$$;
