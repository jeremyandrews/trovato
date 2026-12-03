-- B441: retire stage copies of Live items.
--
-- A copy is a non Live item row whose `item_group_id` has a Live row: the
-- way a stage change to an existing item used to be represented. Each copy
-- becomes a revision of the Live original pending in the copy's stage
-- (`stage_item_revision`), with the copy's current title, status and fields;
-- its stage's aliases and menu links to any form of `/item/{copy}` (the four
-- `stage::plan::item_paths` reads) are repointed to `/item/{original}`; its
-- comments and file references move to the original; then the copy row is
-- deleted. The original's base revision is the revision Live showed when the
-- copy was made: its current revision when that is no newer than the copy
-- (the same second counts as before, and a draft ahead of it is never taken
-- for it), else its newest Live revision no newer than the copy. A Live edit
-- after the copy is still a `live_modified` conflict, as it was. Two copies
-- of one item on one stage: the newer one is the pending revision, the older
-- one stays as history.
--
-- Translations are not revisioned, so a copy's translations cannot become
-- part of the pending revision. They are kept, row for row, in
-- `stage_retired_copy_translation` (with the copy, the original and the
-- stage they belonged to) before the copy goes, rather than dropped.
--
-- The function is kept so a later check (and the B441 test) can run it on
-- one stage; `p_stage` NULL is every stage. It returns what it did.
CREATE TABLE IF NOT EXISTS stage_retired_copy_translation (
    copy_id UUID NOT NULL,
    original_id UUID NOT NULL,
    stage_id UUID NOT NULL,
    language VARCHAR(12) NOT NULL,
    title TEXT NOT NULL,
    fields JSONB NOT NULL,
    created BIGINT,
    changed BIGINT,
    retired_at BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint,
    PRIMARY KEY (copy_id, language)
);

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

        INSERT INTO file_reference (file_id, item_id)
        SELECT file_id, original FROM file_reference WHERE item_id = c.id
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

DO $$
DECLARE
    report JSONB;
BEGIN
    report := stage_retire_item_copies(NULL);
    RAISE NOTICE 'B441 retired stage copies: %', report;
END;
$$;
