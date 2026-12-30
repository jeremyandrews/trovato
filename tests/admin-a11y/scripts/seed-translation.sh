#!/usr/bin/env bash
# Add a second language, Italian, and one item translated into it, to a
# generated site: the pages under /admin/content/{id}/translate have something
# to open only then (BG167d). The original was saved again after its
# translation was written, so the note that says so is on the pages too, and
# each has two versions, so there is something to compare and to go back to.
#
#   TROVATO=target/debug/trovato scripts/seed-translation.sh
#
# Run from the repository root after seed-site.sh has generated the site.
# Needs psql (PSQL, default `psql`).
set -euo pipefail

PSQL="${PSQL:-psql}"
: "${DATABASE_URL:?set DATABASE_URL}"

"$PSQL" "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
BEGIN;
INSERT INTO language (id, label, weight, is_default, direction)
  VALUES ('it', 'Italian', 1, FALSE, 'ltr');

CREATE FUNCTION pg_temp.body(t text) RETURNS jsonb LANGUAGE sql AS
  $$ SELECT jsonb_build_object('field_body', jsonb_build_object('value', '<p>' || t || '</p>', 'format', 'filtered_html')) $$;

-- The original, dated before the generated posts so that no listing's first
-- page changes.
INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, language, item_group_id)
  SELECT '01a2b167-0000-7000-8000-000000000001', 'blog', 'The new oil is in the shop', id, 1,
         946684800, 946771200, pg_temp.body('The olives were picked by hand and pressed the same day.'),
         '0193a5a0-0000-7000-8000-000000000001', 'en', '01a2b167-0000-7000-8000-000000000001'
    FROM users WHERE name = 'gen_admin';
-- Its words in Italian: an item of kind 8, held by the original.
INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, language, item_group_id, kind, host_id)
  SELECT '01a2b167-0000-7000-8000-000000000002', 'translation', 'L''olio nuovo è qui', author_id, 1,
         946688400, 946692000, pg_temp.body('Le olive sono state raccolte a mano e frante la sera stessa.'),
         stage_id, 'it', '01a2b167-0000-7000-8000-000000000002', 8, id
    FROM item WHERE id = '01a2b167-0000-7000-8000-000000000001';

INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, source_revision_id)
  SELECT v.id::uuid, v.item::uuid, i.author_id, v.title, 1, pg_temp.body(v.body), v.at, v.log, v.source::uuid
    FROM (VALUES
      ('01a2b167-0000-7000-8000-000000000011', '01a2b167-0000-7000-8000-000000000001', 'The new oil is in',
       'The olives were picked by hand.', 946684800, 'First saved', NULL),
      ('01a2b167-0000-7000-8000-000000000012', '01a2b167-0000-7000-8000-000000000001', 'The new oil is in the shop',
       'The olives were picked by hand and pressed the same day.', 946771200, 'Saved', NULL),
      ('01a2b167-0000-7000-8000-000000000021', '01a2b167-0000-7000-8000-000000000002', 'È arrivato l''olio nuovo',
       'Le olive sono state raccolte a mano.', 946688400, 'First saved', '01a2b167-0000-7000-8000-000000000011'),
      ('01a2b167-0000-7000-8000-000000000022', '01a2b167-0000-7000-8000-000000000002', 'L''olio nuovo è qui',
       'Le olive sono state raccolte a mano e frante la sera stessa.', 946692000, 'Saved',
       '01a2b167-0000-7000-8000-000000000011')
    ) AS v (id, item, title, body, at, log, source)
    JOIN item i ON i.id = v.item::uuid;

UPDATE item SET current_revision_id = '01a2b167-0000-7000-8000-000000000012'
  WHERE id = '01a2b167-0000-7000-8000-000000000001';
UPDATE item SET current_revision_id = '01a2b167-0000-7000-8000-000000000022'
  WHERE id = '01a2b167-0000-7000-8000-000000000002';
COMMIT;
SQL
