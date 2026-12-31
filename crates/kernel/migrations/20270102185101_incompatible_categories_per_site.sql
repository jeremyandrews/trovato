-- Every site has its own categories (hosted tenancy part S8,
-- docs/design/hosted-tenancy.md, "What S8 built").
--
-- A category is named by its site and its machine name. Until now the machine
-- name alone was the key, so only one site could have a `topics`, and every
-- site read the main site's.
--
-- What this file does:
--
--   1. Stops, naming the tags, when a tag is in a category its site does not
--      read. Nothing is changed then.
--   2. Gives each site its own copy of every category of the main site that no
--      plugin's owner has, and of an owned one when the site holds a tag in it
--      or its owner is an item of the site. The machine name stays, so no tag
--      is written: each names its site and the category already. A site that
--      has a category of the name keeps its own.
--   3. Makes the key the site and the machine name, and what refers to a
--      category name both. A tag with no category of its own site cannot be
--      stored from here on.
--   4. Says what a deletion of a site does: its categories go with it, and it
--      is refused while the site has an item, a tag included.
--
-- The slug of a tag is unique in its category on its site already
-- (`idx_item_tag_slug`); the stages' is made so here.
--
-- The previous release reads a category by its machine name alone and would
-- find one of each site: it must not run beside this one, and the upgrade
-- needs planned downtime (UPGRADING.md).

-- Nothing is written to them until this is done, in the order a site's
-- deletion locks them.
LOCK TABLE tenant IN SHARE ROW EXCLUSIVE MODE;
LOCK TABLE category, category_tag, item IN ACCESS EXCLUSIVE MODE;

-- ---------------------------------------------------------------------------
-- 1. No tag may be left without a category
-- ---------------------------------------------------------------------------

DO $$
DECLARE
    main CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    found TEXT;
    total BIGINT;
BEGIN
    SELECT COUNT(*),
           string_agg(format('%s "%s" of the site "%s" in "%s"', id, title, site, category_id), ', ')
               FILTER (WHERE n <= 10)
      INTO total, found
      FROM (SELECT i.id, i.title, i.category_id, t.machine_name AS site,
                   row_number() OVER (ORDER BY i.tenant_id, i.id) AS n
              FROM (SELECT id, title, category_id, tenant_id FROM item WHERE category_id IS NOT NULL
                    UNION ALL
                    SELECT id, label, category_id, tenant_id FROM category_tag) i
              JOIN tenant t ON t.id = i.tenant_id
             WHERE NOT EXISTS (SELECT 1 FROM category c
                                WHERE c.id = i.category_id AND c.tenant_id IN (i.tenant_id, main))) lost;
    IF total > 0 THEN
        RAISE EXCEPTION '% tag(s) are in a category of another site: %', total, found
            USING ERRCODE = 'foreign_key_violation',
                  HINT = 'Nothing was changed. No screen makes such a tag, and no site shows it. With the version you had, delete each one or move it to a category of its own site, then start this version again.';
    END IF;
END;
$$;

-- ---------------------------------------------------------------------------
-- 2. The key, and each site's copies
-- ---------------------------------------------------------------------------

ALTER TABLE item DROP CONSTRAINT item_category_id_fkey;
ALTER TABLE category_tag DROP CONSTRAINT category_tag_category_id_fkey;
ALTER TABLE category DROP CONSTRAINT category_pkey;
ALTER TABLE category ADD CONSTRAINT category_pkey PRIMARY KEY (tenant_id, id);
-- The key starts with the site.
DROP INDEX idx_category_tenant_id;

INSERT INTO category (tenant_id, id, label, description, hierarchy, weight, owner_type, owner_id, tag_type)
SELECT t.id, c.id, c.label, c.description, c.hierarchy, c.weight, c.owner_type, c.owner_id, c.tag_type
FROM category c
JOIN tenant t ON t.id <> c.tenant_id
WHERE c.tenant_id = '0193a5a0-0001-7000-8000-000000000001'
  AND (c.owner_type IS NULL
       OR EXISTS (SELECT 1 FROM item i WHERE i.category_id = c.id AND i.tenant_id = t.id)
       -- A group is an item, and an owner names it by its id.
       OR EXISTS (SELECT 1 FROM item g
                   WHERE g.tenant_id = t.id
                     AND g.id = CASE WHEN c.owner_id ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
                                     THEN c.owner_id::uuid END))
ON CONFLICT (tenant_id, id) DO NOTHING;

-- ---------------------------------------------------------------------------
-- 3. What refers to a category
-- ---------------------------------------------------------------------------

-- Checked against every row as they are added. A deletion of a category takes
-- its own site's tags, as before.
ALTER TABLE item ADD CONSTRAINT item_category_fkey
    FOREIGN KEY (tenant_id, category_id) REFERENCES category (tenant_id, id) ON DELETE CASCADE;
ALTER TABLE category_tag ADD CONSTRAINT category_tag_category_fkey
    FOREIGN KEY (tenant_id, category_id) REFERENCES category (tenant_id, id) ON DELETE CASCADE;

DROP INDEX idx_category_tag_category_slug;
CREATE UNIQUE INDEX idx_category_tag_category_slug
    ON category_tag (tenant_id, category_id, slug) WHERE slug IS NOT NULL;

-- ---------------------------------------------------------------------------
-- 4. A site's deletion
-- ---------------------------------------------------------------------------

-- Every site has categories now, and they go with it.
ALTER TABLE category DROP CONSTRAINT category_tenant_id_fkey;
ALTER TABLE category ADD CONSTRAINT category_tenant_id_fkey
    FOREIGN KEY (tenant_id) REFERENCES tenant (id) ON DELETE CASCADE;

-- A site with an item was never deleted: `item.tenant_id` refuses it. That key
-- and the two above are checked in no order one can rely on, and the cascade
-- would take a site's tags before the refusal was looked for. So it is looked
-- for first, by name after the triggers that take the site's own tiles and menu
-- links along.
CREATE FUNCTION tenant_with_items_stays() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM item WHERE tenant_id = OLD.id) THEN
        RAISE EXCEPTION 'the site "%" still has items or tags: delete them before the site', OLD.machine_name
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN OLD;
END;
$$;
CREATE TRIGGER tenant_with_items_stays BEFORE DELETE ON tenant
    FOR EACH ROW EXECUTE FUNCTION tenant_with_items_stays();
