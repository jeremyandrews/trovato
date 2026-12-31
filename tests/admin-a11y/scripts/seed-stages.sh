#!/usr/bin/env bash
# Add the stages the stage review and publish screens show (B430), to a
# generated site: "Spring campaign", published once (a new item and an edit
# of a Live item) and then holding one of
# every kind of change and conflict; "Summer launch", which changes an item
# Spring campaign also changes; and "Autumn ideas", which is empty.
#
#   TROVATO=target/debug/trovato scripts/seed-stages.sh
#
# Spring campaign holds a new item with a staged URL alias and menu link, an
# edit of a Live item that was edited on Live after it was staged (Live
# modified), an edit of a Live item Summer launch edits too (cross stage), a
# staged alias to an item only on Summer launch (missing target), and the
# deletion of a Live item that has a Live alias and a Live menu link. Run from
# the repository root after seed-site.sh. Needs psql (PSQL, default `psql`).
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
PSQL="${PSQL:-psql}"
: "${DATABASE_URL:?set DATABASE_URL}"

sql() { "$PSQL" "$DATABASE_URL" -v ON_ERROR_STOP=1 -q "$@"; }

# Helpers for this session: an item with its first revision, and a stage's
# pending revision of a Live item.
HELPERS=$(cat <<'SQL'
CREATE FUNCTION pg_temp.body(t text) RETURNS jsonb LANGUAGE sql AS
  $$ SELECT jsonb_build_object('field_body', jsonb_build_object('value', '<p>' || t || '</p>', 'format', 'filtered_html')) $$;
CREATE FUNCTION pg_temp.item(stage uuid, title text, author text, t text, at bigint) RETURNS uuid LANGUAGE plpgsql AS $$
DECLARE new_id uuid := gen_random_uuid(); new_rev uuid := gen_random_uuid(); who uuid;
BEGIN
  SELECT u.id INTO who FROM users u WHERE u.name = author;
  INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, item_group_id)
    VALUES (new_id, 'blog', title, who, 1, at, at, pg_temp.body(t), stage, new_id);
  INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created)
    VALUES (new_rev, new_id, who, title, 1, pg_temp.body(t), at);
  UPDATE item i SET current_revision_id = new_rev WHERE i.id = new_id;
  RETURN new_id;
END $$;
CREATE FUNCTION pg_temp.pending(stage uuid, target uuid, author text, t text, at bigint) RETURNS void LANGUAGE plpgsql AS $$
DECLARE rev uuid := gen_random_uuid(); who uuid; title text;
BEGIN
  SELECT u.id INTO who FROM users u WHERE u.name = author;
  SELECT i.title INTO title FROM item i WHERE i.id = target;
  INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id)
    VALUES (rev, target, who, title, 1, pg_temp.body(t), at, stage);
  INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, staged_by, staged_at)
    SELECT stage, i.id, rev, i.current_revision_id, who, at FROM item i WHERE i.id = target;
END $$;
CREATE FUNCTION pg_temp.live_edit(target uuid, author text, t text, at bigint) RETURNS void LANGUAGE plpgsql AS $$
DECLARE rev uuid := gen_random_uuid(); who uuid; title text;
BEGIN
  SELECT u.id INTO who FROM users u WHERE u.name = author;
  SELECT i.title INTO title FROM item i WHERE i.id = target;
  INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created)
    VALUES (rev, target, who, title, 1, pg_temp.body(t), at);
  UPDATE item SET current_revision_id = rev, changed = at, fields = pg_temp.body(t) WHERE id = target;
END $$;
CREATE FUNCTION pg_temp.main_link(stage uuid, path text, t text, at bigint) RETURNS void LANGUAGE plpgsql AS $$
DECLARE link uuid := gen_random_uuid(); rev uuid := gen_random_uuid(); nobody uuid := '00000000-0000-0000-0000-000000000000';
  site uuid := '0193a5a0-0001-7000-8000-000000000001'; page uuid := menu_link_target('0193a5a0-0001-7000-8000-000000000001', path); f jsonb;
BEGIN
  PERFORM keep_menu(site, 'main');
  f := CASE WHEN page IS NULL THEN jsonb_build_object('link', jsonb_build_object('uri', path))
            ELSE jsonb_build_object('link', jsonb_build_object('target_item', page), '_path', path) END;
  INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, item_group_id, tenant_id, menu_name)
    VALUES (link, 'menu_link', t, nobody, 1, at, at, f, stage, link, site, 'main');
  INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) VALUES (rev, link, nobody, t, 1, f, at);
  UPDATE item SET current_revision_id = rev WHERE id = link;
END $$;
SQL
)

# The stages, two editors, and the first change of Spring campaign.
sql <<SQL
$HELPERS
INSERT INTO users (id, name, pass, mail, status) VALUES
  (gen_random_uuid(), 'maria', '', 'maria@example.com', 1),
  (gen_random_uuid(), 'tom', '', 'tom@example.com', 1);
DO \$\$
DECLARE now_s bigint := extract(epoch FROM now())::bigint;
  st record;
  delivery uuid;
BEGIN
  FOR st IN SELECT * FROM (VALUES
      ('01a2b430-0000-7000-8000-00000000000a'::uuid, 'Spring campaign', 'spring_campaign', 10),
      ('01a2b430-0000-7000-8000-00000000000b'::uuid, 'Summer launch', 'summer_launch', 11),
      ('01a2b430-0000-7000-8000-00000000000c'::uuid, 'Autumn ideas', 'autumn_ideas', 12)) AS s(id, label, machine, weight)
  LOOP
    INSERT INTO category_tag (id, category_id, label, weight, created, changed)
      VALUES (st.id, 'stages', st.label, st.weight, now_s, now_s);
    INSERT INTO stage_config (tag_id, machine_name, visibility, is_default)
      VALUES (st.id, st.machine, 'internal', false);
  END LOOP;
  PERFORM pg_temp.item('01a2b430-0000-7000-8000-00000000000a', 'Spring campaign announcement', 'maria',
    'Our spring campaign starts next week.', now_s - 7200);
  -- An edit of a Live item, so the publish changes one on Live and its
  -- result compares Live before and after.
  delivery := pg_temp.item('0193a5a0-0000-7000-8000-000000000001', 'Delivery', 'tom',
    'We deliver within the town.', now_s - 90000);
  PERFORM pg_temp.pending('01a2b430-0000-7000-8000-00000000000a', delivery, 'maria',
    'We deliver within the town and to the villages nearby.', now_s - 7100);
END \$\$;
SQL

# Publish it, so the stage has a publish record.
FINGERPRINT=$("$TROVATO" stage review spring_campaign | sed -n 's/^Fingerprint: //p')
"$TROVATO" stage publish spring_campaign --fingerprint "$FINGERPRINT"

# Everything else.
sql <<SQL
$HELPERS
DO \$\$
DECLARE now_s bigint := extract(epoch FROM now())::bigint;
  live uuid := '0193a5a0-0000-7000-8000-000000000001';
  spring uuid := '01a2b430-0000-7000-8000-00000000000a';
  summer uuid := '01a2b430-0000-7000-8000-00000000000b';
  hours uuid; about uuid; winter uuid; landing uuid; teaser uuid;
BEGIN
  -- Live items.
  hours := pg_temp.item(live, 'Opening hours', 'tom', 'Open 9 to 5, Monday to Friday.', now_s - 86400);
  about := pg_temp.item(live, 'About the shop', 'tom', 'A small shop on the corner.', now_s - 86400);
  winter := pg_temp.item(live, 'Winter sale', 'tom', 'Everything half price until March.', now_s - 86400);
  INSERT INTO url_alias (id, source, alias, language, stage_id, created)
    VALUES (gen_random_uuid(), '/item/' || winter, '/winter-sale', 'en', live, now_s - 86400);
  PERFORM pg_temp.main_link(live, '/winter-sale', 'Winter sale', now_s - 86400);

  -- Spring campaign: a new page with its alias and menu link.
  landing := pg_temp.item(spring, 'Spring sale landing page', 'maria', 'Spring sale: a third off all garden tools.', now_s - 3600);
  INSERT INTO url_alias (id, source, alias, language, stage_id, created)
    VALUES (gen_random_uuid(), '/item/' || landing, '/spring-sale', 'en', spring, now_s - 3600);
  PERFORM pg_temp.main_link(spring, '/item/' || landing, 'Spring sale', now_s - 3600);
  -- An edit of Opening hours, then Tom edits it on Live.
  PERFORM pg_temp.pending(spring, hours, 'maria', 'Open 9 to 7, Monday to Saturday, all spring.', now_s - 3000);
  PERFORM pg_temp.live_edit(hours, 'tom', 'Open 9 to 5, Monday to Friday. Closed on public holidays.', now_s - 1800);
  -- An edit of About the shop, which Summer launch edits too.
  PERFORM pg_temp.pending(spring, about, 'maria', 'A small shop on the corner, now with a garden centre.', now_s - 2900);
  PERFORM pg_temp.pending(summer, about, 'tom', 'A small shop on the corner, open late all summer.', now_s - 2800);
  -- Summer launch: a new teaser page, and Spring campaign's alias to it.
  teaser := pg_temp.item(summer, 'Summer launch teaser', 'tom', 'Something new is coming in June.', now_s - 2700);
  INSERT INTO url_alias (id, source, alias, language, stage_id, created)
    VALUES (gen_random_uuid(), '/item/' || teaser, '/summer-preview', 'en', spring, now_s - 2600);
  -- The deletion of Winter sale.
  INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at, deleted_by)
    SELECT spring, 'item', winter::text, now_s - 2500, u.id FROM users u WHERE u.name = 'maria';
END \$\$;
SQL
