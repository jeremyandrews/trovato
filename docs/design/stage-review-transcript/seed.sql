-- B429 transcript seed, as B441 left it: a stage "spring" with one of each
-- conflict kind and a deletion with a Live alias; a second stage "autumn"
-- that also edits an item. An edit of a Live item in a stage is a pending
-- revision of that item (item_revision.stage_id, stage_item_revision), never
-- a copy.
\set now `date +%s`
INSERT INTO users (id, name, pass, mail, status, is_admin) VALUES
 ('00000000-0000-7000-8000-00000000a001','anna','x','anna@example.com',1,false),
 ('00000000-0000-7000-8000-00000000a002','ben','x','ben@example.com',1,false);
INSERT INTO category_tag (id, category_id, label, description, weight, created, changed) VALUES
 ('00000000-0000-7000-8000-00000000b001','stages','Spring launch',NULL,10,:now,:now),
 ('00000000-0000-7000-8000-00000000b002','stages','Autumn refresh',NULL,11,:now,:now);
INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) VALUES
 ('00000000-0000-7000-8000-00000000b001','spring','internal',false),
 ('00000000-0000-7000-8000-00000000b002','autumn','internal',false);
-- items: (id, stage, title, group, at)
CREATE TEMP TABLE seed_items (id uuid, stage uuid, title text, grp uuid, at bigint, author uuid);
INSERT INTO seed_items VALUES
 -- Live originals
 ('00000000-0000-7000-8000-0000000c0001','0193a5a0-0000-7000-8000-000000000001','About us',NULL,:now-86400*10,'00000000-0000-7000-8000-00000000a001'),
 ('00000000-0000-7000-8000-0000000c0002','0193a5a0-0000-7000-8000-000000000001','Pricing',NULL,:now-86400*10,'00000000-0000-7000-8000-00000000a001'),
 ('00000000-0000-7000-8000-0000000c0003','0193a5a0-0000-7000-8000-000000000001','Old offer',NULL,:now-86400*10,'00000000-0000-7000-8000-00000000a001'),
 -- spring: a new page
 ('00000000-0000-7000-8000-0000000d0001','00000000-0000-7000-8000-00000000b001','Spring sale',NULL,:now-86400*3,'00000000-0000-7000-8000-00000000a002'),
 -- autumn: a page only on autumn
 ('00000000-0000-7000-8000-0000000e0002','00000000-0000-7000-8000-00000000b002','Autumn lookbook',NULL,:now-86400*2,'00000000-0000-7000-8000-00000000a001');
INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, item_group_id)
 SELECT id, NULL, 'page', title, author, 1, at, at, 0, 0,
        jsonb_build_object('body', jsonb_build_object('value', title || ': the Live text.', 'format', 'plain_text')),
        stage, COALESCE(grp, id) FROM seed_items;
INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created)
 SELECT ('00000000-0000-7000-9000-' || right(replace(id::text,'-',''),12))::uuid, id, author, title, 1,
        jsonb_build_object('body', jsonb_build_object('value', title || ': the Live text.', 'format', 'plain_text')), at
 FROM seed_items;
UPDATE item i SET current_revision_id = ('00000000-0000-7000-9000-' || right(replace(i.id::text,'-',''),12))::uuid
 FROM seed_items s WHERE s.id = i.id;
-- Ben edits About us and Pricing in spring three days ago, and Anna edits
-- Pricing in autumn two days ago: a pending revision of each item on its
-- stage, based on the item's current revision then.
INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id) VALUES
 ('00000000-0000-7000-9000-0000000d0002','00000000-0000-7000-8000-0000000c0001','00000000-0000-7000-8000-00000000a002','About us',1,
  '{"body": {"value": "About us: open every day this spring, 9 to 7.", "format": "plain_text"}}',:now-86400*3,'00000000-0000-7000-8000-00000000b001'),
 ('00000000-0000-7000-9000-0000000d0003','00000000-0000-7000-8000-0000000c0002','00000000-0000-7000-8000-00000000a002','Pricing',1,
  '{"body": {"value": "Pricing: spring prices.", "format": "plain_text"}}',:now-86400*3,'00000000-0000-7000-8000-00000000b001'),
 ('00000000-0000-7000-9000-0000000e0001','00000000-0000-7000-8000-0000000c0002','00000000-0000-7000-8000-00000000a001','Pricing',1,
  '{"body": {"value": "Pricing: autumn prices.", "format": "plain_text"}}',:now-86400*2,'00000000-0000-7000-8000-00000000b002');
INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, staged_by, staged_at)
 SELECT r.stage_id, r.item_id, r.id, i.current_revision_id, r.author_id, r.created
 FROM item_revision r JOIN item i ON i.id = r.item_id WHERE r.stage_id IS NOT NULL;
-- Anna edits About us on Live two days ago, a day after spring edited it.
INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) VALUES
 ('00000000-0000-7000-9000-0000000c1001','00000000-0000-7000-8000-0000000c0001','00000000-0000-7000-8000-00000000a001','About us',1,
  '{"body": {"value": "About us: open weekdays, 9 to 5.", "format": "plain_text"}}',:now-86400*2);
UPDATE item SET current_revision_id='00000000-0000-7000-9000-0000000c1001', changed=:now-86400*2,
 fields='{"body": {"value": "About us: open weekdays, 9 to 5.", "format": "plain_text"}}'
 WHERE id='00000000-0000-7000-8000-0000000c0001';
-- spring aliases and menu link: one for the new page, one to an autumn only page (missing target)
INSERT INTO url_alias (id, source, alias, language, stage_id, created) VALUES
 ('00000000-0000-7000-8000-0000000f0001','/item/00000000-0000-7000-8000-0000000d0001','/spring-sale','en','00000000-0000-7000-8000-00000000b001',:now),
 ('00000000-0000-7000-8000-0000000f0002','/item/00000000-0000-7000-8000-0000000e0002','/lookbook','en','00000000-0000-7000-8000-00000000b001',:now),
 -- Live alias of About us, which spring edits
 ('00000000-0000-7000-8000-0000000f0004','/item/00000000-0000-7000-8000-0000000c0001','/about-us','en','0193a5a0-0000-7000-8000-000000000001',:now-86400*10),
 -- Live alias of the page spring deletes
 ('00000000-0000-7000-8000-0000000f0003','/item/00000000-0000-7000-8000-0000000c0003','/old-offer','en','0193a5a0-0000-7000-8000-000000000001',:now-86400*10);
INSERT INTO menu_link (id, menu_name, path, title, stage_id, created, changed) VALUES
 ('00000000-0000-7000-8000-0000000f1001','main','/spring-sale','Spring sale','00000000-0000-7000-8000-00000000b001',:now,:now),
 ('00000000-0000-7000-8000-0000000f1002','main','/old-offer','Old offer','0193a5a0-0000-7000-8000-000000000001',:now-86400*10,:now-86400*10);
-- spring deletes Old offer
INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at, deleted_by) VALUES
 ('00000000-0000-7000-8000-00000000b001','item','00000000-0000-7000-8000-0000000c0003',:now-86400,'00000000-0000-7000-8000-00000000a002');
