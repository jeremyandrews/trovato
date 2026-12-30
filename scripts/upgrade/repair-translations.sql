-- Makes room for the upgrade that turns translations into items, where a stored
-- translation cannot be one. UPGRADING.md, "Translations are items", has the
-- query that lists them, and says what each needs. Works on 0.107.0 and later,
-- before the upgrade or on a database it has stopped at.
--
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f repair-translations.sql
--
-- It copies every row it touches, as it was and with every column, to the table
-- `translation_set_aside`, and then
--
--   * cuts a title of more than 255 characters to 255;
--   * removes a translation of a comment or of a form submission, and one into
--     the language its item is written in.
--
-- A language the site does not have is not repaired here: add it. It is one
-- transaction, and does nothing a second time. `translation_move_test` runs it.
BEGIN;

CREATE TABLE IF NOT EXISTS translation_set_aside (
    set_aside TIMESTAMPTZ NOT NULL DEFAULT now(),
    why TEXT NOT NULL,
    stored_in TEXT NOT NULL,
    item_id UUID NOT NULL,
    language TEXT NOT NULL,
    title TEXT,
    fields JSONB,
    created BIGINT,
    changed BIGINT,
    machine_draft BOOLEAN,
    -- Of a retired stage copy alone.
    copy_id UUID,
    stage_id UUID,
    retired_at BIGINT
);

DO $$
DECLARE
    -- The table, and the column that names the item.
    source RECORD;
    -- An item of 0.107 has no kind, and is neither a comment nor a form submission.
    kind CONSTANT TEXT := '(to_jsonb(i) ->> ''kind'')::int';
    refused CONSTANT TEXT := kind || ' IN (1, 3) OR i.language = t.language';
    removed BIGINT;
    cut BIGINT;
BEGIN
    FOR source IN SELECT * FROM (VALUES
        ('item_translation', 'item_id'),
        ('stage_retired_copy_translation', 'original_id')) s(name, item)
    LOOP
        CONTINUE WHEN to_regclass(source.name) IS NULL;
        EXECUTE format(
            'INSERT INTO translation_set_aside
                 (why, stored_in, item_id, language, title, fields, created, changed,
                  machine_draft, copy_id, stage_id, retired_at)
             SELECT CASE WHEN %4$s = 1 THEN ''of a comment''
                         WHEN %4$s = 3 THEN ''of a form submission''
                         WHEN i.language = t.language THEN ''in the language of the item''
                         ELSE ''its title was cut'' END,
                    %1$L, t.%2$I, t.language, t.title, t.fields, t.created, t.changed,
                    (r.whole ->> ''machine_draft'')::boolean, (r.whole ->> ''copy_id'')::uuid,
                    (r.whole ->> ''stage_id'')::uuid, (r.whole ->> ''retired_at'')::bigint
             FROM %1$I t JOIN item i ON i.id = t.%2$I CROSS JOIN LATERAL (SELECT to_jsonb(t)) r(whole)
             WHERE %3$s OR length(t.title) > 255', source.name, source.item, refused, kind);
        EXECUTE format('DELETE FROM %I t USING item i WHERE i.id = t.%I AND (%s)',
                       source.name, source.item, refused);
        GET DIAGNOSTICS removed = ROW_COUNT;
        EXECUTE format('UPDATE %I t SET title = left(t.title, 255) FROM item i
                        WHERE i.id = t.%I AND length(t.title) > 255', source.name, source.item);
        GET DIAGNOSTICS cut = ROW_COUNT;
        RAISE NOTICE '%: % removed, % titles cut', source.name, removed, cut;
    END LOOP;
END;
$$;
COMMIT;
