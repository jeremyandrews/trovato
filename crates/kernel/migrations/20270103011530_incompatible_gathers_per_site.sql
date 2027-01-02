-- Every site has its own gathers (hosted tenancy part S7,
-- docs/design/hosted-tenancy.md, "What S7 built").
--
-- `gather_query` holds what the code ships, the catalogue, and keeps its key:
-- released plugin migrations write it by id alone. `site_gather_query` holds
-- every gather of every site, the main site included: the ones it wrote, its
-- copies of catalogue gathers it changed, and its copies of the main site's
-- templates. A site is served its own gathers and the catalogue's, its own
-- first.
--
-- What this file does:
--
--   1. Stops, before it changes anything, when two gathers one site serves
--      claim one address, naming them.
--   2. The table of the sites' gathers, with the rows that named a site moved
--      into it.
--   3. Takes the site's column from `gather_query`.
--
-- Which of the rows left in `gather_query` somebody changed or wrote only the
-- kernel knows, by the definitions it ships, so the first start divides them,
-- before it answers a request (`crates/kernel/src/services/catalogue_split.rs`).
--
-- The previous release reads every gather from `gather_query`, and does not
-- start on this table: the upgrade needs planned downtime (UPGRADING.md).

-- ---------------------------------------------------------------------------
-- 1. Two gathers one site serves at one address
-- ---------------------------------------------------------------------------

-- Of two such gathers one was served and the other left out, by a rule that
-- changes here: the site's own is served first from now on, where the shared one
-- was. So the operator settles it while the release before still runs.
DO $$
DECLARE
    total BIGINT;
    found TEXT;
BEGIN
    WITH written AS (
        -- Every address a gather asks to be served at, as it is written.
        SELECT g.query_id, g.tenant_id, r.route ->> 'path' AS path
          FROM gather_query g
         CROSS JOIN LATERAL jsonb_array_elements(
                   CASE WHEN jsonb_typeof(g.display -> 'routes') = 'array'
                        THEN g.display -> 'routes' ELSE '[]'::jsonb END) AS r(route)
         WHERE jsonb_typeof(r.route) = 'object'
        UNION ALL
        SELECT f.query_id, f.tenant_id, address.path
          FROM (SELECT g.query_id, g.tenant_id, g.display, feed.path
                  FROM gather_query g
                 CROSS JOIN LATERAL (
                       SELECT g.display #>> '{feed,path}' AS path
                       UNION ALL
                       SELECT more.path
                         FROM jsonb_array_elements_text(
                                  CASE WHEN jsonb_typeof(g.display #> '{feed,paths}') = 'array'
                                       THEN g.display #> '{feed,paths}' ELSE '[]'::jsonb END)
                              AS more(path)) feed
                 WHERE jsonb_typeof(g.display -> 'feed') = 'object'
                   -- One with an argument no route of the gather takes is not
                   -- served at all.
                   AND (feed.path !~ '\{' OR EXISTS (
                           SELECT 1 FROM jsonb_path_query(g.display, '$.routes[*].params[*].segment') s
                            WHERE position('{' || (s #>> '{}') || '}' IN feed.path) > 0))) f
         CROSS JOIN LATERAL (
               SELECT f.path
               UNION ALL
               -- The Atom document beside it (`routes::feed::atom_path`): the
               -- last segment's ending replaced, or added when it has none.
               SELECT parts.dir || '/' || parts.stem || '.atom'
                 FROM (SELECT substring(f.path FROM '^(.*)/[^/]*$') AS dir,
                              CASE WHEN last.name ~ '^.+\.[^.]*$'
                                   THEN substring(last.name FROM '^(.+)\.[^.]*$')
                                   ELSE last.name END AS stem,
                              last.name
                         FROM (SELECT substring(f.path FROM '[^/]*$') AS name) last) parts
                WHERE parts.name <> '' AND parts.name !~ '[{}]' AND parts.name !~ '^.+\.atom$'
               ) AS address(path)
    ), claims AS (
        -- Two addresses that differ only in the name of an argument are one.
        SELECT DISTINCT w.query_id, w.tenant_id,
               regexp_replace(w.path, '\{[^/}]*\}', '{}', 'g') AS shape,
               min(w.path) OVER (PARTITION BY w.query_id,
                                 regexp_replace(w.path, '\{[^/}]*\}', '{}', 'g')) AS path,
               COALESCE(g.definition -> 'network_wide' = 'true'::jsonb, FALSE) AS network_wide
          FROM written w
          JOIN gather_query g ON g.query_id = w.query_id
         WHERE w.path LIKE '/%'
           -- A plugin that is off serves none of its gathers, and nobody can
           -- change them at /admin/gather.
           AND NOT EXISTS (SELECT 1 FROM plugin_status p
                            WHERE p.name = g.plugin AND p.status = 0)
    ), clashes AS (
        SELECT a.query_id AS one, b.query_id AS other, a.path,
               COALESCE(a.tenant_id, b.tenant_id, '0193a5a0-0001-7000-8000-000000000001') AS site
          FROM claims a
          JOIN claims b ON b.shape = a.shape AND a.query_id < b.query_id
         WHERE (a.tenant_id IS NULL OR b.tenant_id IS NULL OR a.tenant_id = b.tenant_id)
           -- A site does not serve a network wide gather, so its own has the
           -- address to itself there.
           AND NOT ((a.network_wide OR b.network_wide)
                    AND COALESCE(a.tenant_id, b.tenant_id, '0193a5a0-0001-7000-8000-000000000001')
                        <> '0193a5a0-0001-7000-8000-000000000001')
    ), numbered AS (
        SELECT c.*, t.machine_name, row_number() OVER (ORDER BY t.machine_name, c.path, c.one, c.other) AS n
          FROM clashes c JOIN tenant t ON t.id = c.site
    )
    SELECT count(*), string_agg(format('%s and %s at %s on the site "%s"', one, other, path, machine_name),
                                '; ' ORDER BY n) FILTER (WHERE n <= 20)
      INTO total, found
      FROM numbered;
    IF total > 0 THEN
        RAISE EXCEPTION '% pair(s) of gathers ask for one address on one site: %. This migration changed nothing. Start the version before this one, give one of each pair another address or delete it at /admin/gather, then upgrade again.', total, found
            USING ERRCODE = 'unique_violation';
    END IF;
END;
$$;

-- ---------------------------------------------------------------------------
-- 2. The gathers of the sites
-- ---------------------------------------------------------------------------

CREATE TABLE site_gather_query (
    tenant_id UUID NOT NULL REFERENCES tenant (id) ON DELETE CASCADE,
    query_id VARCHAR(64) NOT NULL,
    label VARCHAR(255) NOT NULL,
    description TEXT,
    definition JSONB NOT NULL,
    display JSONB NOT NULL,
    plugin VARCHAR(64) NOT NULL,
    created BIGINT NOT NULL,
    changed BIGINT NOT NULL,
    -- Whether a new site is given a copy: the main site's choice.
    template BOOLEAN NOT NULL DEFAULT FALSE,
    -- Whether the site was given the row and has not saved it since. Such a
    -- gather gets no redirect from `/gather/{id}` to its own address, which the
    -- site did not have when the gather was every site's.
    given BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (tenant_id, query_id),
    CONSTRAINT site_gather_query_template_is_the_main_sites
        CHECK (NOT template OR tenant_id = '0193a5a0-0001-7000-8000-000000000001')
);

INSERT INTO site_gather_query (tenant_id, query_id, label, description, definition, display,
                               plugin, created, changed)
SELECT tenant_id, query_id, label, description, definition, display, plugin, created, changed
  FROM gather_query
 WHERE tenant_id IS NOT NULL;

DELETE FROM gather_query WHERE tenant_id IS NOT NULL;

-- Where a copy came from goes with the copy.
CREATE FUNCTION site_gather_query_forget_origin() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM template_origin
     WHERE tenant_id = OLD.tenant_id AND kind = 'gather' AND template_id = OLD.query_id;
    RETURN NULL;
END;
$$;

CREATE TRIGGER site_gather_query_forget_origin AFTER DELETE ON site_gather_query
    FOR EACH ROW EXECUTE FUNCTION site_gather_query_forget_origin();

-- ---------------------------------------------------------------------------
-- 3. The catalogue alone
-- ---------------------------------------------------------------------------

ALTER TABLE gather_query DROP COLUMN tenant_id;

-- An install nobody has set up yet holds only what the code ships.
INSERT INTO catalogue_split (kind, finished)
SELECT 'gather', EXTRACT(EPOCH FROM NOW())::BIGINT
WHERE NOT EXISTS (SELECT 1 FROM site_config WHERE key = 'installed' AND value = 'true'::jsonb)
  AND NOT EXISTS (SELECT 1 FROM tenant WHERE id <> '0193a5a0-0001-7000-8000-000000000001')
  AND NOT EXISTS (SELECT 1 FROM users WHERE service_kind IS NULL
                  AND id <> '00000000-0000-0000-0000-000000000000');
