-- Every site has its own group types (hosted tenancy part S10,
-- docs/design/hosted-tenancy.md, "What S10 built").
--
-- A group type is known by its site and its machine name, which is also the
-- item type of its groups. Until now a row with no site was the network's, and
-- every site's groups of the name followed it. From here on such a row is the
-- main site's, and a template for the others: a site reads the rows that name
-- it, and no other.
--
-- What this file does:
--
--   1. Stops, before it changes anything, when a site has a type of a name the
--      network has too, naming them: no release could store one.
--   2. Gives every other site its own copy of each type of the network, whether
--      it has a group of it or not, as the row stands. A group names its type
--      by the machine name, which stays, so no group, member, role or content
--      is written.
--   3. Gives a site the item types such a copy is made of that it lacks: the
--      main site's templates, as `trovato site adopt-template` copies them.
--   4. Ends the rule that a name is the network's or the sites', and puts the
--      new one into two functions, which every statement uses that looks a
--      group's type up.
--
-- The previous release reads a row with no site as every site's, beside the
-- site's own of the same name: it must not run beside this one, and the upgrade
-- needs planned downtime (UPGRADING.md).

-- No site, type or group is written until this is done.
LOCK TABLE tenant IN SHARE ROW EXCLUSIVE MODE;
LOCK TABLE group_type IN ACCESS EXCLUSIVE MODE;
LOCK TABLE item_type, site_item_type IN SHARE ROW EXCLUSIVE MODE;

-- ---------------------------------------------------------------------------
-- 1. One name, one rule
-- ---------------------------------------------------------------------------

DO $$
DECLARE
    total BIGINT;
    found TEXT;
BEGIN
    SELECT count(*),
           string_agg(format('"%s" of the site "%s"', machine_name, site), ', ' ORDER BY n)
               FILTER (WHERE n <= 20)
      INTO total, found
      FROM (SELECT s.machine_name, t.machine_name AS site,
                   row_number() OVER (ORDER BY s.machine_name, t.machine_name) AS n
              FROM group_type s
              JOIN group_type g ON g.machine_name = s.machine_name AND g.tenant_id IS NULL
              JOIN tenant t ON t.id = s.tenant_id) clash;
    IF total > 0 THEN
        RAISE EXCEPTION '% group type(s) have the name of a type of the network: %. This migration changed nothing. Start the version before this one, delete the row of the site or the one of the network, whose rules its groups must not follow, from the table group_type, then upgrade again.', total, found
            USING ERRCODE = 'unique_violation';
    END IF;
END;
$$;

DROP TRIGGER group_type_no_shadow ON group_type;
DROP FUNCTION group_type_no_shadow();

-- ---------------------------------------------------------------------------
-- 2. Each site's copies
-- ---------------------------------------------------------------------------

INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id)
SELECT g.machine_name, g.label, g.config, g.created, g.changed, t.id
  FROM group_type g
  JOIN tenant t ON t.id <> '0193a5a0-0001-7000-8000-000000000001'
 WHERE g.tenant_id IS NULL;

-- ---------------------------------------------------------------------------
-- 3. The item types they are made of
-- ---------------------------------------------------------------------------

-- Of a release before item types were divided between the code's and the main
-- site's there is none to copy yet (`template` is false for each): every site
-- reads them, and the first start gives each its own.
DO $$
DECLARE
    need RECORD;
BEGIN
    FOR need IN
        WITH named AS (
            SELECT machine_name AS type FROM group_type WHERE tenant_id IS NULL
            UNION
            SELECT c.entry ->> 'item_type'
              FROM group_type g
             CROSS JOIN LATERAL jsonb_array_elements(
                       CASE WHEN jsonb_typeof(g.config) = 'object'
                             AND jsonb_typeof(g.config -> 'content_types') = 'array'
                            THEN g.config -> 'content_types' ELSE '[]'::jsonb END) AS c(entry)
             WHERE g.tenant_id IS NULL AND jsonb_typeof(c.entry) = 'object'
        ), missing AS (
            SELECT t.id AS site, t.machine_name, m.type, m.settings, 1 AS step
              FROM named n
              JOIN item_type m ON m.type = n.type AND m.template
              JOIN tenant t ON t.id <> '0193a5a0-0001-7000-8000-000000000001'
             WHERE NOT EXISTS (SELECT 1 FROM site_item_type o
                                WHERE o.tenant_id = t.id AND o.type = m.type)
        )
        SELECT site, machine_name, type, step FROM missing
        UNION
        -- The type of the comments on one goes before it.
        SELECT m.site, m.machine_name, c.type, 0
          FROM missing m
          JOIN item_type c ON c.type = btrim(m.settings ->> 'comment_type')
                          AND c.template AND c.kind = 'comment'
         WHERE NOT EXISTS (SELECT 1 FROM site_item_type o
                            WHERE o.tenant_id = m.site AND o.type = c.type)
        ORDER BY site, step, type
    LOOP
        -- A rule of the site's own past may refuse a definition (the name of a
        -- field was one of a link). The site then goes on without the type, as
        -- it was.
        BEGIN
            INSERT INTO site_item_type (tenant_id, type, label, description, has_title,
                                        title_label, plugin, settings, kind)
            SELECT need.site, m.type, m.label, m.description, m.has_title, m.title_label,
                   m.plugin, m.settings, m.kind
              FROM item_type m WHERE m.type = need.type
            ON CONFLICT (tenant_id, type) DO NOTHING;
            INSERT INTO site_search_field_config (tenant_id, item_type, field_name, id, weight)
            SELECT need.site, w.item_type, w.field_name, w.id, w.weight
              FROM site_search_field_config w
             WHERE w.tenant_id = '0193a5a0-0001-7000-8000-000000000001'
               AND w.item_type = need.type
            ON CONFLICT DO NOTHING;
            INSERT INTO site_lens_config (tenant_id, item_type, lens, config, changed)
            SELECT need.site, l.item_type, l.lens, l.config, l.changed
              FROM site_lens_config l
             WHERE l.tenant_id = '0193a5a0-0001-7000-8000-000000000001'
               AND l.item_type = need.type
            ON CONFLICT DO NOTHING;
            -- As for every type a site is given: its background work may create
            -- items of it.
            INSERT INTO role_permissions (role_id, permission)
            SELECT r.id, 'create ' || m.type || ' content'
              FROM roles r JOIN item_type m ON m.type = need.type
             WHERE r.tenant_id = need.site AND r.machine_name = 'system'
               AND m.kind NOT IN ('comment', 'tag', 'menu_link', 'translation', 'profile')
            ON CONFLICT DO NOTHING;
        EXCEPTION WHEN integrity_constraint_violation OR check_violation OR unique_violation THEN
            RAISE WARNING 'the site "%" was not given the item type "%" of the main site: %',
                need.machine_name, need.type, SQLERRM;
        END;
    END LOOP;
END;
$$;

-- ---------------------------------------------------------------------------
-- 4. The rule
-- ---------------------------------------------------------------------------

-- The group type `p_name` of the site `p_tenant` (the main site when null): one
-- row, or none when the site has no such type. Written so that the planner puts
-- it into the statement that calls it: an item `i` is a group when
--     EXISTS (SELECT 1 FROM group_type_of(i.tenant_id, i.type))
CREATE FUNCTION group_type_of(p_tenant UUID, p_name TEXT)
RETURNS TABLE (machine_name TEXT, label TEXT, config JSONB)
LANGUAGE sql STABLE AS $$
    SELECT s.machine_name::text, s.label::text, s.config FROM group_type s
    WHERE s.tenant_id = p_tenant AND s.machine_name = p_name
      AND p_tenant <> '0193a5a0-0001-7000-8000-000000000001'::uuid
    UNION ALL
    SELECT m.machine_name::text, m.label::text, m.config FROM group_type m
    WHERE m.tenant_id IS NULL AND m.machine_name = p_name
      AND COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
          = '0193a5a0-0001-7000-8000-000000000001'::uuid
$$;

-- Every group type of the site `p_tenant` (the main site when null).
CREATE FUNCTION group_types_of(p_tenant UUID)
RETURNS TABLE (machine_name TEXT, label TEXT, config JSONB)
LANGUAGE sql STABLE AS $$
    SELECT s.machine_name::text, s.label::text, s.config FROM group_type s
    WHERE s.tenant_id = p_tenant
      AND p_tenant <> '0193a5a0-0001-7000-8000-000000000001'::uuid
    UNION ALL
    SELECT m.machine_name::text, m.label::text, m.config FROM group_type m
    WHERE m.tenant_id IS NULL
      AND COALESCE(p_tenant, '0193a5a0-0001-7000-8000-000000000001'::uuid)
          = '0193a5a0-0001-7000-8000-000000000001'::uuid
$$;

-- Where a copy came from goes with the copy.
CREATE FUNCTION group_type_forget_origin() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM template_origin
     WHERE tenant_id = OLD.tenant_id AND kind = 'group_type' AND template_id = OLD.machine_name;
    RETURN NULL;
END;
$$;

CREATE TRIGGER group_type_forget_origin AFTER DELETE ON group_type
    FOR EACH ROW WHEN (OLD.tenant_id IS NOT NULL) EXECUTE FUNCTION group_type_forget_origin();
