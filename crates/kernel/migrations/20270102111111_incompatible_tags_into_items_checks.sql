-- Tags become items, 3 of 3: the checks and the end of the moved rows (BG11
-- part 13).
--
-- Fails the upgrade, naming what is wrong, unless every tag listed by the
-- first file is an item of kind tag in its category, on its site, with its
-- label, description, slug, weight, dates, parents and one revision. Then:
--
--   * `item_tag_index` names its tags as items, so a post's entry goes with
--     its tag item, as it went with the row;
--   * the moved rows leave `category_tag`, which keeps the stages alone and
--     takes nothing else from now on;
--   * `category_tag_hierarchy`, which no stage needs, goes, and a view of the
--     same name and columns over `item_tag_parent` takes its place: a root tag
--     has one row with no parent, as before;
--   * `category_tag_rows` shows the tag items under the columns of
--     `category_tag`, with the stages: what a gather or a plugin that names
--     `category_tag` reads from now on (`gather::joinable`);
--   * the `tagged` counts need nothing: they are kept by tag id, and the ids
--     are the same.
DO $$
DECLARE
    wrong BIGINT;
    example UUID;
BEGIN
    SELECT count(*), (array_agg(t.id ORDER BY t.id))[1] INTO wrong, example
    FROM tag_move m
    JOIN category_tag t ON t.id = m.id
    LEFT JOIN item i ON i.id = t.id AND i.kind = 2 AND i.category_id = t.category_id
    WHERE i.id IS NULL
       OR (i.tenant_id, i.created, i.changed, i.title, i.status, i.stage_id)
          IS DISTINCT FROM (t.tenant_id, t.created, t.changed, t.label::text, 1::smallint,
                            '0193a5a0-0000-7000-8000-000000000001'::uuid)
       OR i.fields->>'description' IS DISTINCT FROM t.description
       OR i.fields->>'slug' IS DISTINCT FROM t.slug::text
       OR (i.fields->>'weight')::int IS DISTINCT FROM t.weight::int
       OR (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) <> 1
       OR NOT EXISTS (SELECT 1 FROM item_revision r WHERE r.id = i.current_revision_id);
    IF wrong > 0 THEN
        RAISE EXCEPTION 'the tags move left % tag(s) that are not items as they were, among them %', wrong, example;
    END IF;
    SELECT count(*), (array_agg(e.tag_id ORDER BY e.tag_id))[1] INTO wrong, example
    FROM tag_move_parent e
    WHERE NOT EXISTS (SELECT 1 FROM item_tag_parent p
                      WHERE p.tag_id = e.tag_id AND p.parent_id = e.parent_id)
       -- Containment, not the field's elements: an item of another kind may hold
       -- a `parent` that is no list (a menu link's), and the plan may read it.
       OR NOT EXISTS (SELECT 1 FROM item i
                      WHERE i.id = e.tag_id AND i.fields->'parent' @> to_jsonb(e.parent_id::text));
    IF wrong > 0 THEN
        RAISE EXCEPTION 'the tags move left % link(s) of a tag to its parent unwritten, among them tag %', wrong, example;
    END IF;
END
$$;

-- A post's entry under a tag goes with the tag item. An entry under a stage
-- names no tag, and none was ever written (`aggregate::tag_index`).
DELETE FROM item_tag_index x
WHERE NOT EXISTS (SELECT 1 FROM item i WHERE i.id = x.tag_id AND i.category_id IS NOT NULL);
ALTER TABLE item_tag_index DROP CONSTRAINT IF EXISTS item_tag_index_tag_id_fkey;
ALTER TABLE item_tag_index
    ADD CONSTRAINT item_tag_index_tag_id_fkey FOREIGN KEY (tag_id) REFERENCES item(id) ON DELETE CASCADE;

-- The old hierarchy goes first: the delete below would cascade into it.
DROP TABLE category_tag_hierarchy;
DROP FUNCTION category_tag_hierarchy_moved();

-- The moved rows go, and only stages are rows of the table from now on.
DROP TRIGGER category_tag_moved ON category_tag;
DROP FUNCTION category_tag_moved();
DELETE FROM category_tag t USING tag_move m WHERE t.id = m.id;
ALTER TABLE category_tag ADD CONSTRAINT category_tag_stages_only CHECK (category_id = 'stages');
COMMENT ON TABLE category_tag IS 'The workflow stages. Every other tag is an item of kind tag (BG11 part 13).';

DROP PROCEDURE tags_into_items(INT);
DROP TABLE tag_move_parent;
DROP TABLE tag_move;

-- Read only, as the comment view is.
CREATE FUNCTION tag_view_read_only() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'tags are items: "%" is only read (% refused)', TG_TABLE_NAME, TG_OP
        USING HINT = 'Write a tag through the category service, the category routes or the item API (save-item).';
END;
$$;

-- The old columns, in their order. `id` was a serial number no reader could
-- rely on; it is NULL.
CREATE VIEW category_tag_hierarchy AS
SELECT NULL::integer AS id, e.tag_id, e.parent_id, e.tenant_id
FROM item_tag_parent e
UNION ALL
SELECT NULL::integer, i.id, NULL::uuid, i.tenant_id
FROM item i
WHERE i.category_id IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM item_tag_parent e WHERE e.tag_id = i.id);
COMMENT ON VIEW category_tag_hierarchy IS 'The parents of the tag items under the columns of the table they replaced, a root with one row of no parent. Read only.';
CREATE TRIGGER tag_view_read_only INSTEAD OF INSERT OR UPDATE OR DELETE ON category_tag_hierarchy
    FOR EACH ROW EXECUTE FUNCTION tag_view_read_only();

-- The columns of `category_tag`, in its order, over the tag items and the
-- stages. The weight and the slug as `content::tag_kind` reads them, and as the
-- indexes of the tag items hold them, so a read by slug or label is one index
-- range: the label and the slug are `text`, which the old columns compare as.
CREATE VIEW category_tag_rows AS
SELECT i.id,
       i.category_id,
       i.title AS label,
       COALESCE(i.fields->'description'->>'value', i.fields->>'description') AS description,
       LEAST(GREATEST(ROUND(COALESCE(trovato_field_numeric(
           COALESCE(i.fields->'weight'->'value', i.fields->'weight')), 0)), -32768), 32767)::smallint AS weight,
       i.created,
       i.changed,
       COALESCE(i.fields->'slug'->>'value', i.fields->>'slug') AS slug,
       i.tenant_id
FROM item i
WHERE i.category_id IS NOT NULL
UNION ALL
SELECT t.id, t.category_id, t.label::text, t.description, t.weight, t.created, t.changed, t.slug::text,
       t.tenant_id
FROM category_tag t;
COMMENT ON VIEW category_tag_rows IS 'The tag items and the stages under the columns of category_tag: what a gather or a plugin naming category_tag reads. Read only.';
CREATE TRIGGER tag_view_read_only INSTEAD OF INSERT OR UPDATE OR DELETE ON category_tag_rows
    FOR EACH ROW EXECUTE FUNCTION tag_view_read_only();

ANALYZE item;
ANALYZE item_tag_parent;
