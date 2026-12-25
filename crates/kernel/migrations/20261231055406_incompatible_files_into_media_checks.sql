-- Files move into media, 3 of 3: the checks (BG15 part 5).
--
-- Fails the upgrade, naming what is wrong, unless:
--
--   - every permanent file has a media item of its own site as its owner;
--   - every item of a media type is of kind media, and no other item is;
--   - the media items are those there were and those the move made, and the old
--     ones have the revisions they had, one more for each item made, less those
--     that gave way to an old `media` item.
--
-- Then it removes what only the move used: the procedure, its functions and its
-- three working tables; and puts back the two trigger functions the first file
-- lifted (`item_set_kind`, `item_type_keep_kind`), as
-- `20261231003300_item_kinds.sql` defines them, so no setting changes an
-- item's kind any more.
--
-- Safe to run again: the counts are compared only while they are kept.
DO $$
DECLARE
    media_code CONSTANT SMALLINT := item_kind_code('media');
    wrong BIGINT;
    unused BIGINT;
    expected RECORD;
BEGIN
    SELECT count(*) INTO wrong FROM file_managed f
    WHERE f.status = 1 AND NOT EXISTS (
        SELECT 1 FROM item i
        WHERE i.id = f.media_id AND i.tenant_id = f.tenant_id AND i.kind = media_code);
    IF wrong > 0 THEN
        RAISE EXCEPTION 'the files move left % permanent file(s) without a media item of their site', wrong;
    END IF;

    SELECT count(*) INTO wrong FROM item i
    LEFT JOIN item_type t ON t.type = i.type
    WHERE (i.kind = media_code) <> (COALESCE(t.kind, 'content') = 'media');
    IF wrong > 0 THEN
        RAISE EXCEPTION 'the files move left % item(s) whose kind is not their type''s', wrong;
    END IF;

    IF to_regclass('files_into_media_count') IS NOT NULL THEN
        FOR expected IN EXECUTE $q$
            WITH c AS (SELECT max(n) FILTER (WHERE what = 'permanent files') AS files,
                              max(n) FILTER (WHERE what = 'media items') AS items,
                              max(n) FILTER (WHERE what = 'media revisions') AS revisions,
                              max(n) FILTER (WHERE what = 'media items made') AS made
                       FROM files_into_media_count)
                 , gone AS (SELECT count(*) AS items, COALESCE(sum(s.revisions), 0) AS revisions
                          FROM files_into_media_spare s
                          WHERE NOT EXISTS (SELECT 1 FROM item i WHERE i.id = s.id))
            SELECT 'permanent files' AS what, c.files AS wanted,
                   (SELECT count(*) FROM file_managed WHERE status = 1) AS found FROM c
            UNION ALL
            SELECT 'media items', c.items + c.made - gone.items,
                   (SELECT count(*) FROM item WHERE kind = item_kind_code('media')) FROM c, gone
            UNION ALL
            SELECT 'media revisions', (c.revisions + c.made - gone.revisions)::bigint,
                   (SELECT count(*) FROM item_revision r JOIN item i ON i.id = r.item_id
                    WHERE i.kind = item_kind_code('media')) FROM c, gone
        $q$ LOOP
            IF expected.wanted <> expected.found THEN
                RAISE EXCEPTION 'the files move expected % % and found %',
                    expected.wanted, expected.what, expected.found;
            END IF;
        END LOOP;

        -- Not a mistake, and worth a word: media have no page of their own, so
        -- a published item of the old `media` type that no item uses is no
        -- longer public, nor is its file.
        SELECT count(*) INTO unused FROM item i
        WHERE i.type = 'media' AND i.kind = media_code AND i.status = 1
          AND NOT EXISTS (SELECT 1 FROM item_reference r WHERE r.target_id = i.id);
        IF unused > 0 THEN
            RAISE WARNING '% published media item(s) are used by no item: visitors can no longer open them or their files (see UPGRADING.md)', unused;
        END IF;
    END IF;
END
$$;

DROP PROCEDURE IF EXISTS files_into_media(INT);
DROP FUNCTION IF EXISTS files_into_media_uris(JSONB);
DROP FUNCTION IF EXISTS files_into_media_ids(JSONB);
DROP FUNCTION IF EXISTS files_into_media_uuids(JSONB);
DROP TABLE IF EXISTS files_into_media_type;
DROP TABLE IF EXISTS files_into_media_count;
DROP TABLE IF EXISTS files_into_media_spare;

-- Set `item.kind` from the item's type, whatever the writer sent. Changing an
-- item's type to a type of another kind is refused.
CREATE OR REPLACE FUNCTION item_set_kind() RETURNS trigger AS $$
DECLARE
    type_kind SMALLINT;
BEGIN
    -- FOR SHARE, not the FOR KEY SHARE of the type check: a change of the
    -- type's kind (an update of a non-key column) waits for this insert to
    -- commit, where its `EXISTS` then sees the item, and an insert that finds
    -- the kind mid-change waits for it and reads the committed one.
    SELECT item_kind_code(kind) INTO type_kind FROM item_type WHERE type = NEW.type FOR SHARE;
    NEW.kind := COALESCE(type_kind, 0);
    IF TG_OP = 'UPDATE' AND NEW.kind IS DISTINCT FROM OLD.kind THEN
        RAISE EXCEPTION 'cannot change the type of item % from % to %: their kinds differ (% and %)',
            OLD.id, OLD.type, NEW.type, OLD.kind, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_set_kind';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- A type's kind cannot change once it has items. `idx_item_type` serves the
-- `EXISTS`.
CREATE OR REPLACE FUNCTION item_type_keep_kind() RETURNS trigger AS $$
BEGIN
    IF NEW.kind IS DISTINCT FROM OLD.kind
       AND EXISTS (SELECT 1 FROM item WHERE type = OLD.type) THEN
        RAISE EXCEPTION 'cannot change the kind of item type % from % to %: it has items',
            OLD.type, OLD.kind, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_type_keep_kind';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
