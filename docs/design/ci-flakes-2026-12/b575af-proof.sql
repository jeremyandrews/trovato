-- B575af: the plan of group_relationship_same_site's lookup on statistics
-- taken before a bulk load into item, and after an ANALYZE.
--
-- Run against a scratch database of your own that the test harness has
-- migrated (one integration target run against it is enough) and that
-- nothing else uses: it reindexes item, which locks the table meanwhile.
--
--   psql "$DATABASE_URL" -f docs/design/ci-flakes-2026-12/b575af-proof.sql
--
-- It reproduces what the conversation seed met in pass 1 of CI shard 3: the
-- last ANALYZE of item saw 4 live rows in about 150 pages, then the seed
-- wrote 290,000 items in one transaction (which also keeps autovacuum off
-- the table), then inserted 200,000 memberships. Every membership fires the
-- trigger, whose lookup is planned once for the whole statement.
--
-- It checks both plans and stops with an error if either is not the one
-- named below. Autovacuum is off for item while it runs, so nothing can
-- analyze the table between the load and the first plan. Everything it
-- writes is removed at the end. If it stops on an error after the first
-- transaction, remove by hand the items whose author is the user
-- b575af00-0000-4000-8000-000000000001, then that user, then run
-- ALTER TABLE item RESET (autovacuum_enabled).

\set ON_ERROR_STOP on
\pset pager off

-- item as the earlier targets of the shard leave it in the stalled run: 152
-- pages, 4 live rows, analyzed then, and index keys above the range the
-- load writes (earlier tests' random ids), so the load splits item_pkey
-- pages in the middle as it did there (2026 pages). REINDEX first so the
-- indexes start as compact as a fresh database's, whatever ran on this one
-- before. The PostgreSQL planner then sees what the stalled run's snapshot
-- recorded (docs/design/ci-flakes-2026-12/b575af-cause.md).
ALTER TABLE item SET (autovacuum_enabled = false);
REINDEX TABLE item;
BEGIN;
INSERT INTO users (id, name, pass, mail, status, is_admin)
VALUES ('b575af00-0000-4000-8000-000000000001', 'b575af_proof', 'x', 'b575af_proof@example.invalid', 1, false);
ALTER TABLE item DISABLE TRIGGER USER;
INSERT INTO item (id, type, title, author_id, status, created, changed, fields)
SELECT ('f575af01-0000-4000-8000-' || lpad(to_hex(n), 12, '0'))::uuid, 'page', 'earlier ' || n,
       'b575af00-0000-4000-8000-000000000001', 1, 0, 0, '{}'
FROM generate_series(1, 6800) AS n;
-- Every item with this author is the script's own: the INSERT above fails
-- if the user already exists.
DELETE FROM item WHERE author_id = 'b575af00-0000-4000-8000-000000000001' AND title NOT IN ('earlier 1', 'earlier 2', 'earlier 3', 'earlier 4');
ALTER TABLE item ENABLE TRIGGER USER;
COMMIT;
ANALYZE item;
SELECT 'statistics before the load' AS at, relname, relpages, reltuples FROM pg_class
WHERE relname IN ('item', 'item_pkey', 'idx_item_tenant_id') ORDER BY relname;

-- The seed's bulk load, row for row the shape conversation_seed writes:
-- 100,000 conversations, then 190,000 messages (ten in each of the first
-- 10,000 conversations, one in each of the rest), in one transaction with
-- the item triggers off.
BEGIN;
ALTER TABLE item DISABLE TRIGGER USER;
INSERT INTO item (id, type, title, author_id, status, created, changed, fields)
SELECT ('b575afc0-0000-4000-8000-' || lpad(to_hex(c), 12, '0'))::uuid, 'page', 'b575af conversation ' || c,
       'b575af00-0000-4000-8000-000000000001', 1, 1700000000 + c, 1700000000 + c, '{}'
FROM generate_series(1, 100000) AS c;
INSERT INTO item (id, type, title, author_id, status, created, changed, fields)
SELECT ('b575afd0-0000-4000-8000-' || lpad(to_hex(c * 16 + j), 12, '0'))::uuid, 'page', 'b575af message ' || c || ' ' || j,
       'b575af00-0000-4000-8000-000000000001', 1, 1700000000 + c, 1700000000 + c,
       '{"body": {"value": "hello", "format": "plain_text"}}'
FROM generate_series(1, 100000) AS c, LATERAL generate_series(1, CASE WHEN c <= 10000 THEN 10 ELSE 1 END) AS j;
ALTER TABLE item ENABLE TRIGGER USER;
COMMIT;
SELECT 'after the load, not analyzed' AS at, relname, relpages, reltuples, pg_relation_size(oid) / 8192 AS actual_pages
FROM pg_class WHERE relname IN ('item', 'item_pkey', 'idx_item_tenant_id') ORDER BY relname;

-- The trigger's lookup, as PL/pgSQL runs it: a prepared statement whose
-- generic plan, when it is not dearer than the first five custom plans,
-- serves every row after them. Forced here to show it at once.
SET plan_cache_mode = force_generic_plan;
PREPARE same_site(uuid, uuid) AS SELECT 1 FROM item g WHERE g.id = $1 AND g.tenant_id = $2;

-- Stops the script unless the plan scans idx_item_tenant_id (stale = true)
-- or does not (stale = false).
CREATE FUNCTION b575af_plan_check(stale boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    line text;
    plan text := '';
BEGIN
    FOR line IN EXECUTE 'EXPLAIN EXECUTE same_site(''b575afc0-0000-4000-8000-000000000001'', ''0193a5a0-0001-7000-8000-000000000001'')' LOOP
        plan := plan || line || E'\n';
    END LOOP;
    IF (plan LIKE '%Bitmap Index Scan on idx_item_tenant_id%') <> stale THEN
        RAISE EXCEPTION 'unexpected plan (stale statistics: %):%', stale, E'\n' || plan;
    END IF;
    RETURN CASE WHEN stale THEN 'stale statistics: idx_item_tenant_id, as in the stall'
                ELSE 'after ANALYZE: no scan of idx_item_tenant_id' END;
END;
$$;
EXPLAIN (ANALYZE, COSTS, TIMING OFF, SUMMARY OFF)
    EXECUTE same_site('b575afc0-0000-4000-8000-000000000001', '0193a5a0-0001-7000-8000-000000000001');
SELECT b575af_plan_check(true);

-- The fix: ANALYZE between the bulk load and the statements that read it.
ANALYZE item;
SELECT 'after ANALYZE' AS at, relpages, reltuples FROM pg_class WHERE relname = 'item';
EXPLAIN (ANALYZE, COSTS, TIMING OFF, SUMMARY OFF)
    EXECUTE same_site('b575afc0-0000-4000-8000-000000000001', '0193a5a0-0001-7000-8000-000000000001');
SELECT b575af_plan_check(false);
DEALLOCATE same_site;
DROP FUNCTION b575af_plan_check(boolean);
RESET plan_cache_mode;

BEGIN;
ALTER TABLE item DISABLE TRIGGER USER;
DELETE FROM item WHERE author_id = 'b575af00-0000-4000-8000-000000000001';
ALTER TABLE item ENABLE TRIGGER USER;
COMMIT;
DELETE FROM users WHERE id = 'b575af00-0000-4000-8000-000000000001';
ALTER TABLE item RESET (autovacuum_enabled);
VACUUM (ANALYZE) item;
