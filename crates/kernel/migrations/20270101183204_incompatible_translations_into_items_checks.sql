-- Translations become items, 3 of 3: the checks and the end of the table
-- (BG167).
--
-- Fails the upgrade, naming what is wrong, unless every translation whose item
-- exists is an item of kind translation of it, with its language, title, dates
-- and draft mark, one version, and words that show what the row's words showed,
-- field by field. Then:
--
--   * a field that is the same in every language by its type, and in which a
--     translation holds another value than its original's, is made
--     translatable, because the page shows that value today. The output names
--     each one;
--   * the table goes, with the rows whose item was deleted before (the query
--     that saves them is in UPGRADING.md);
--   * a view with its name and columns takes its place, which refuses writes.

DO $$
DECLARE
    wrong BIGINT;
    example TEXT;
    turned RECORD;
BEGIN
    WITH moved AS (
        SELECT t.*, i.id AS translation, i.title AS i_title, i.fields AS words, i.created AS i_created,
               i.changed AS i_changed, i.status, i.stage_id, i.tenant_id AS i_tenant,
               i.current_revision_id, o.fields AS original, o.stage_id AS o_stage, o.tenant_id AS o_tenant,
               translation_definitions(o.type, o.tenant_id) AS definitions
        FROM item_translation t
        JOIN item o ON o.id = t.item_id
        LEFT JOIN item i ON i.kind = 8 AND i.host_id = t.item_id AND i.language = t.language
    )
    SELECT count(*), min(format('item %s, language %s', m.item_id, m.language)) INTO wrong, example
    FROM moved m
    LEFT JOIN item_revision r ON r.id = m.current_revision_id AND r.item_id = m.translation
    WHERE m.translation IS NULL
       OR (m.i_title, m.i_created, m.i_changed, m.status, m.stage_id, m.i_tenant)
          IS DISTINCT FROM (m.title, m.created, m.changed, 1::smallint, m.o_stage, m.o_tenant)
       OR (r.title, r.fields, r.status, r.ai_generated)
          IS DISTINCT FROM (m.i_title, m.words, 1::smallint, m.machine_draft)
       -- By value: every field the row had is what the item says for it, or
       -- what the original says where the item leaves it to the original.
       OR CASE WHEN jsonb_typeof(m.fields) = 'object' THEN EXISTS (
              SELECT 1 FROM jsonb_each(m.fields) f
              WHERE f.value IS DISTINCT FROM CASE
                  WHEN m.words ? f.key THEN m.words -> f.key
                  WHEN m.words -> '_words' -> f.key ? 'title' THEN
                      CASE WHEN m.words -> '_words' -> f.key ->> 'title' = '' AND NOT f.value ? 'title'
                           THEN (m.original -> f.key) - 'title'
                           ELSE (m.original -> f.key) || (m.words -> '_words' -> f.key) END
                  ELSE m.original -> f.key END)
              -- And nothing was added.
              OR EXISTS (SELECT 1 FROM jsonb_object_keys(m.words - '_words') k WHERE NOT m.fields ? k)
          ELSE COALESCE(m.words -> '_fields', 'null') <> m.fields END;
    IF wrong > 0 THEN
        RAISE EXCEPTION 'the move left % translation(s) that are not items as they were, among them %', wrong, example;
    END IF;

    -- A value of a shared field is in a translation item only when it differs.
    FOR turned IN
        SELECT o.type, CASE WHEN s.type IS NULL THEN NULL ELSE o.tenant_id END AS site,
               d.def ->> 'field_name' AS field, count(*) AS n
        FROM item t
        JOIN item o ON o.id = t.host_id
        LEFT JOIN site_item_type s ON s.type = o.type AND s.tenant_id = o.tenant_id
             AND o.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
        CROSS JOIN LATERAL jsonb_array_elements(translation_definitions(o.type, o.tenant_id)) AS d(def)
        WHERE t.kind = 8 AND t.fields ? (d.def ->> 'field_name')
          AND translation_part(d.def) <> 'whole'
        GROUP BY 1, 2, 3 ORDER BY 1, 2, 3
    LOOP
        IF turned.site IS NULL THEN
            UPDATE item_type y SET settings = jsonb_set(y.settings, '{fields}', (
                SELECT jsonb_agg(CASE WHEN f ->> 'field_name' = turned.field
                    THEN f || jsonb_build_object('settings',
                        CASE WHEN jsonb_typeof(f -> 'settings') = 'object' THEN f -> 'settings' ELSE '{}' END
                        || '{"translatable": true}') ELSE f END ORDER BY n)
                FROM jsonb_array_elements(y.settings -> 'fields') WITH ORDINALITY AS e(f, n)))
            WHERE y.type = turned.type;
        ELSE
            UPDATE site_item_type y SET settings = jsonb_set(y.settings, '{fields}', (
                SELECT jsonb_agg(CASE WHEN f ->> 'field_name' = turned.field
                    THEN f || jsonb_build_object('settings',
                        CASE WHEN jsonb_typeof(f -> 'settings') = 'object' THEN f -> 'settings' ELSE '{}' END
                        || '{"translatable": true}') ELSE f END ORDER BY n)
                FROM jsonb_array_elements(y.settings -> 'fields') WITH ORDINALITY AS e(f, n)))
            WHERE y.type = turned.type AND y.tenant_id = turned.site;
        END IF;
        RAISE WARNING 'translations: the field "%" of the type "%"% is now translatable: % translation(s) hold another value than their item. Export the type to your config files (UPGRADING.md).',
            turned.field, turned.type,
            CASE WHEN turned.site IS NULL THEN '' ELSE format(' of the site %s', turned.site) END, turned.n;
    END LOOP;

    SELECT count(*) INTO wrong FROM item_translation t
    WHERE NOT EXISTS (SELECT 1 FROM item i WHERE i.id = t.item_id);
    IF wrong > 0 THEN
        RAISE WARNING 'translations: % translation(s) of items that were deleted before this upgrade went with the table.', wrong;
    END IF;
END;
$$;

DROP TABLE item_translation;
DROP FUNCTION IF EXISTS item_translation_tenant();
DROP PROCEDURE translations_into_items(INT);

-- The checks above queue constraints, and a table with checks waiting is not
-- altered.
SET CONSTRAINTS ALL IMMEDIATE;

-- The old name, for what reads it: a site's own gathers and plugins. The
-- columns are the table's. A link holds its title alone, under `_words`.
CREATE VIEW item_translation AS
SELECT i.host_id AS item_id,
       i.language,
       i.title::text AS title,
       i.fields,
       i.created,
       i.changed,
       i.tenant_id,
       COALESCE(r.ai_generated, false) AS machine_draft
FROM item i
LEFT JOIN item_revision r ON r.id = i.current_revision_id
WHERE i.kind = 8 AND i.status = 1
  AND i.stage_id = '0193a5a0-0000-7000-8000-000000000001';
COMMENT ON VIEW item_translation IS 'The published translations on Live under the columns of the table they replaced. Read only: a translation is written as an item, through the item API.';
CREATE TRIGGER item_translation_read_only INSTEAD OF INSERT OR UPDATE OR DELETE ON item_translation
    FOR EACH ROW EXECUTE FUNCTION item_translation_read_only();

ANALYZE item;
ANALYZE item_revision;
