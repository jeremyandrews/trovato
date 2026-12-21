# B575af: the conversation plan test's 25 minute pass 1

`group_conversation_plan_test::the_inbox_and_the_thread_read_through_indexes`
takes about 60 s in CI. On 2026-12-19 and 20 it took 1540.8 s, 1475.1 s,
1847.9 s and 1584.5 s in pass 1 of Test shard 3 (runs 50555501982,
50575995100, 50577648646 on `main` 476cff10e, and 50588667381), and about
45 to 60 s in pass 2 of the same jobs. One of the four (50575995100) ran on a
branch without PR 710, so PR 710 is not the cause.

## The slow statement

The seed's memberships INSERT (`conversation_seed::Seed::rows`, 200,000 rows
into `group_relationship` from `b298d_seed_plan`). Every row fires the
`BEFORE INSERT` trigger `group_relationship_same_site`, which runs

```sql
IF NOT EXISTS (
    SELECT 1 FROM item g WHERE g.id = NEW.group_id AND g.tenant_id = NEW.tenant_id
) THEN
```

PL/pgSQL prepares that lookup once per session. Under the default
`plan_cache_mode`, after five custom plans PostgreSQL compares their average
cost with the generic plan's, and keeps the generic one for every later row
when it is not dearer. On the statistics below it is cheaper: on the proof's
statistics, a custom plan of the same lookup (`force_custom_plan`) probes `item_pkey` at cost 44.42 against
the generic plan's 36.22, so after the fifth row the generic plan is kept,
and the backtrace below shows the stalled backend running its scan. A running
statement does not pick up a new plan: invalidations are processed when a
lock is newly taken, and each row's lookup only takes again the locks on
`item` the statement already holds, so an ANALYZE during it changes nothing
for it.

The generic plan is chosen from the statistics of `item` at the moment the
INSERT starts. The seed has just written 290,000 items in one transaction
and starts the INSERT as soon as it commits. Autovacuum cannot analyze rows
before their transaction commits, the transaction's lock keeps it off the
table meanwhile (`skipping vacuum of "item" --- lock not available` in every
stalled job's PostgreSQL log, 3 to 12 s into the test), and after the commit
it has not come round again yet. So the statistics are those of the last
ANALYZE before the seed, which saw the few items the earlier targets of the
shard left.

In the stalled local runs the snapshot taken just before the INSERT reads:

```
pg_class item relpages=152 reltuples=4 actual_pages=8783
pg_stats item.tenant_id n_distinct=-0.25 mcv={0193a5a0-0001-7000-8000-000000000001} freqs={1}
index item_pkey relpages=18 reltuples=4 actual_pages=2026
index idx_item_tenant_id relpages=6 reltuples=4 actual_pages=236
plan same_site: Bitmap Heap Scan on item g  (cost=20.43..36.23 rows=1 width=4)
  Recheck Cond: (tenant_id = $2)  Filter: (id = $1)
  ->  Bitmap Index Scan on idx_item_tenant_id  (cost=0.00..20.43 rows=4 width=0)
```

The planner believes `item` holds about 230 rows and that the tenant index
finds 4 of them, a hair cheaper than a probe of `item_pkey` (36.40). Every
one of the 290,000 items has that tenant, so each membership reads the whole
tenant index and every heap page of `item`, about 7 ms a row here and more on
a CI runner: 200,000 rows take the 25 minutes. The grouped messages INSERT
after it fires the same lookup twice a row.

Which of the two near equal plans wins depends on small differences in what
the last ANALYZE saw (rows, pages, index sizes): in the local runs `item`
was last analyzed at 4 to 8 rows in about 150 pages whether it stalled or
not, and the runs that did not stall took 38 s. That is why it is
intermittent, why it depends on what
the earlier targets of the shard did (different predecessors stalled too),
and why no pass 2 we saw stalled: by then `item` was last analyzed by pass
1's own seed and cleanup.

## Evidence

- The checkpoints logged during each CI stall wrote steadily to 9 files
  (`sync files=9`): `group_relationship`'s heap and its 8 indexes, the
  memberships INSERT.
- A backtrace of a stalled backend (local lane, `gdb -p`) was in
  `ExecBRInsertTriggers` → `plpgsql_call_handler` → `SPI_execute_plan_with_paramlist`
  → `ExecSetParamPlan` (the `EXISTS`) → `btgetbitmap` / `_bt_next` /
  `tbm_begin_iterate`: a bitmap index scan over many entries per row.
- Replaying shard 3 up to the target on fresh PostgreSQL 16 databases, the
  diagnostic snapshot before the memberships INSERT named the generic plan
  in 16 runs: the 5 runs whose plan scanned `idx_item_tenant_id` all stalled,
  the 11 whose plan probed `item_pkey` all took 37.7 to 50.3 s
  (`b575af-before.md`).

## Proof

`b575af-proof.sql` reproduces it deterministically on a scratch database:
it leaves `item` with 4 live rows in 152 pages and analyzes it, writes the
seed's 290,000 items in one transaction, and explains the trigger's lookup
as a generic plan. It forces the generic plan (`plan_cache_mode =
force_generic_plan`) to show it on the first execution rather than the
sixth, and explains the subquery of the `EXISTS` on its own, the scan the
backtrace shows; it stops with an error unless the plan before `ANALYZE`
scans `idx_item_tenant_id` and the plan after it does not:

```
 Bitmap Heap Scan on item g  (cost=20.43..36.22 rows=1 width=4) (actual rows=1 loops=1)
   Recheck Cond: (tenant_id = $2)
   Filter: (id = $1)
   Rows Removed by Filter: 290003
   Heap Blocks: exact=8337
   ->  Bitmap Index Scan on idx_item_tenant_id  (cost=0.00..20.43 rows=4 width=0) (actual rows=296800 loops=1)
         Index Cond: (tenant_id = $2)
```

then runs `ANALYZE item` and explains it again:

```
 Index Only Scan using idx_item_site_page on item g  (cost=0.42..8.44 rows=1 width=4) (actual rows=1 loops=1)
   Index Cond: ((tenant_id = $2) AND (id = $1))
```

## Fix

The seed analyzes `item` as soon as the transaction that writes the items
commits, before the memberships and grouped messages INSERTs read them row
by row. Those statements then plan on statistics that include what it
wrote, whatever the earlier targets left. The seed's final `VACUUM ANALYZE`
of its four tables, before the EXPLAINs the test asserts on, is unchanged,
so the plans the test checks are planned on the same statistics as
before. The test's assertions, the seed's shape and its cleanup are
unchanged; `group_conversation_bench_test` uses the same `Seed::write` and
gets the same fix.

## Not changed

`group_relationship_same_site` itself. Its two column lookup is what lets
the planner choose a non selective index, but only on statistics taken
before a bulk load of `item`, and only for as long as the session keeps the
plan without processing an invalidation. The kernel inserts one relationship
per statement (`group/service.rs`, `group/flows.rs`, `import/group.rs`), so
outside a seed like this one the window is short, though a long import
transaction that bulk loads items and then adds group content could meet
it. Rewriting the lookup to probe `item` by id alone would take the choice
away; that is a migration with production reach of its own, so it is a
follow up rather than part of this fix.
