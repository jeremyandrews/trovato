# Relationship gathers at scale (B379b)

`crates/kernel/tests/gather_relationship_bench_test.rs`, ignored by default:

```sh
cargo test -p trovato-kernel --test gather_relationship_bench_test -- --ignored --nocapture
```

The plan test `crates/kernel/tests/gather_relationship_plan_test.rs` runs in CI on
a tenth of the data and asserts on `EXPLAIN (FORMAT JSON)`, no timing. Both build the
data through `tests/gather_relationship_seed/mod.rs`. The gather
behind them is described in [Filtering on related
tables](../design/Design-Query-Engine.md#filtering-on-related-tables).

## Environment

Measured on 2026-12-07 (the item access pass wired into the service run) on a cloud pod with 8 vCPU and 28 GiB of memory, the
kernel's debug test build, against PostgreSQL 16.16 (Debian pgdg) in a sidecar
container with `shared_buffers = 128MB` and `work_mem = 4MB`, otherwise idle.
The database container is CPU throttled (see "Pacing" below).

## Data set

Seeded in about 100 seconds with `generate_series`, in a schema the test creates
and drops (`bench_gr_big`; a pool whose connections search it first runs the gather
engine unchanged). `item` in that schema is a copy of the migrated table with the
migrated table's own btree indexes (read from `public.item` at seed time, so a
migration that loses the composite index loses it in the benchmark too).

| Table | Rows |
|---|---|
| users (numbers only, no table) | 100,000 |
| `item`, published, `created` spread over two years | 1,000,000 |
| authors | 10% of users (the first 10,000) write 80% of the items, about 80 each; the other 90,000 share 200,000 |
| `bench_follow(follower_id, followed_id, created)`, unique `(follower_id, followed_id)`, registered with that `unique_keys` | 500 for each of 1,000 viewers (500,000) |
| `bench_follow_term(follower_id, term_id)`, unique | 50 terms for each viewer, of 5,000 |
| `bench_item_term(item_id, term_id)`, unique, plus `(term_id, item_id)` | one term per item |
| `bench_mute(muter_id, muted_id)`, unique | 20 prolific authors per viewer |

The kernel has no table linking items to terms: `category_tag` holds the terms
themselves and an item names its terms in its fields. `bench_item_term` stands
for the link table a site registers as a joinable table when it wants a term
feed; the Q3 plan therefore rests on that table's own indexes.

Two cohorts of 500 viewers: **active** follows 450 prolific authors and 50 others
(a feed of about 36,000 items); **sparse** follows 500 authors with one to three
items each (about 950 items). `VACUUM ANALYZE` after seeding. The item heap is 174 MB,
the new index 56 MB, `item_pkey` 30 MB, against `shared_buffers` of 128 MB.

## The queries

Each is built by the gather engine from a definition, never written by hand
(`seed::follow_feed()` and `seed::or_feed()`); the statements below are what it
printed for the first active viewer.

**Q1 and Q2, the follow feed**, page 1 and page 10 of 20 (only the two `LIMIT`s and
the `OFFSET` differ; Q2's probe limit is 200 and its window `LIMIT 20 OFFSET 180`).
This is the keyed page the builder emits for an `exists` whose keys are one owner's:

```sql
SELECT "item".* FROM "item" WHERE "item"."status" = '1' AND "item"."id" IN (SELECT "x"."id" FROM (SELECT "f"."followed_id" AS "key" FROM "bench_follow" AS "f" WHERE "f"."follower_id" = '6046ed2b-80f4-629d-d392-63746f2a25b5') AS "gather_keys" INNER JOIN LATERAL (SELECT "item"."created", "item"."id" FROM "item" WHERE "item"."status" = '1' AND "item"."author_id" = "gather_keys"."key" ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 20) AS "x" ON TRUE ORDER BY "x"."created" DESC, "x"."id" DESC LIMIT 20 OFFSET 0) ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 20
```

Plan (active, 15 ms with `EXPLAIN ANALYZE` overhead): `Index Only Scan using
bench_follow_key` yields 500 keys; a `Nested Loop` with `Index Only Scan using
idx_item_author_published_created` under a `Limit` (18 rows a loop, 9,096 rows)
feeds a top 20 `Sort`; 20 `Index Scan using item_pkey` fetch the rows. Sparse:
the same, 2 rows a probe, 993 rows, 5 ms. The work is bounded by the number of
follows, not by how often they post.

**Q3, the OR feed**: followed author, or an item carrying a term the viewer
follows (through `bench_item_term`, then `bench_follow_term`), excluding muted
authors (`not_exists`). Not keyed (it is in an `or` group), so it stays `EXISTS`:

```sql
SELECT "item".* FROM "item" WHERE "item"."status" = '1' AND (NOT EXISTS(SELECT 1 FROM "bench_mute" AS "mu" WHERE "mu"."muted_id" = "item"."author_id" AND "mu"."muter_id" = '6046ed2b-80f4-629d-d392-63746f2a25b5')) AND (EXISTS(SELECT 1 FROM "bench_follow" AS "f" WHERE "f"."followed_id" = "item"."author_id" AND "f"."follower_id" = '6046ed2b-80f4-629d-d392-63746f2a25b5') OR EXISTS(SELECT 1 FROM "bench_item_term" AS "it" WHERE "it"."item_id" = "item"."id" AND EXISTS(SELECT 1 FROM "bench_follow_term" AS "ft" WHERE "ft"."term_id" = "it"."term_id" AND "ft"."follower_id" = '6046ed2b-80f4-629d-d392-63746f2a25b5'))) ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 20 OFFSET 0
```

Plan: `Index Scan Backward using idx_item_created` with the two hashed subplans (500
follows by `bench_follow_key`; the 50 followed terms joined by index to
`bench_item_term_by_term`, 10,000 rows) and an anti join to `bench_mute_key`. It
stays fast in both cohorts because the term side matches 1% of items whoever the
viewer follows, so the backward walk finds a page within a few hundred rows. The
link table needs `(term_id, item_id)` besides its key: without it the hashed term
subplan was a sequential scan of the 1,000,000 row link table, 480 ms.

**Q4, the pager's count of Q1** (not keyed, which only pages):

```sql
SELECT COUNT(*) FROM "item" WHERE "item"."status" = '1' AND EXISTS(SELECT 1 FROM "bench_follow" AS "f" WHERE "f"."followed_id" = "item"."author_id" AND "f"."follower_id" = '6046ed2b-80f4-629d-d392-63746f2a25b5')
```

Plan: `Nested Loop` of `Index Only Scan using bench_follow_key` and `Index Only
Scan using idx_item_author_published_created` (35,895 rows, no heap fetches), 13 ms
active, 3 to 4 ms sparse. The budget is met, so the pager keeps counting.

## Results

200 timed runs per query per cohort over the first 200 sampled viewers, each viewer's
statement built fresh, after two untimed passes over the same 200 viewers. SQL is
the statement run on a pool connection, rows fetched. "Through GatherService" is
`GatherService::execute_definition` for Q1 page 1 (the access pass included, the
viewer holding `access content`).

| Cohort | Query | p50 ms | p95 ms | max ms | Budget p95 ms | Met |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| active | Q1 follow feed, page 1 | 7.07 | 8.63 | 9.30 | 20 | yes |
| active | Q2 follow feed, page 10 | 13.83 | 17.34 | 27.00 | 60 | yes |
| active | Q3 or feed, page 1 | 6.59 | 8.12 | 8.88 | 50 | yes |
| active | Q4 count of Q1 | 8.66 | 10.81 | 11.95 | 100 | yes |
| active | Q1 through GatherService | 64.27 | 76.07 | 99.07 | 100 | yes |
| sparse | Q1 follow feed, page 1 | 3.01 | 3.80 | 5.81 | 20 | yes |
| sparse | Q2 follow feed, page 10 | 3.12 | 4.12 | 5.11 | 60 | yes |
| sparse | Q3 or feed, page 1 | 8.07 | 10.07 | 11.51 | 50 | yes |
| sparse | Q4 count of Q1 | 2.36 | 3.09 | 3.44 | 100 | yes |
| sparse | Q1 through GatherService | 49.26 | 62.77 | 75.44 | 100 | yes |

### Pacing

The timed runs are separated by 50 ms of think time (`GATHER_BENCH_PACE_MS`, 0 to
turn it off). Back to back on this pod, PostgreSQL's container stalls about 50 ms
after about 45 ms of CPU, whatever the query: a pure CPU statement
(`SELECT sum(i) FROM generate_series(1, 150000)`) took 40 ms or 90 ms in a regular
pattern, and the server side `Execution Time` of Q1 was 6 to 8 ms with a 55 ms
outlier every fifth statement on one connection, and 6 to 8 ms throughout with a
`pg_sleep(0.05)` between. The same run unpaced, with the same plans:

| Cohort | Query | p50 ms | p95 ms | max ms | Budget p95 ms | Met |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| active | Q1 follow feed, page 1 | 7.62 | 26.75 | 41.48 | 20 | no |
| active | Q2 follow feed, page 10 | 15.12 | 53.93 | 72.47 | 60 | yes |
| active | Q3 or feed, page 1 | 6.26 | 20.71 | 31.56 | 50 | yes |
| active | Q4 count of Q1 | 8.56 | 36.95 | 48.56 | 100 | yes |
| active | Q1 through GatherService | 84.16 | 108.39 | 132.45 | 100 | no |
| sparse | Q1 follow feed, page 1 | 2.79 | 3.73 | 7.38 | 20 | yes |
| sparse | Q2 follow feed, page 10 | 2.68 | 3.36 | 12.78 | 60 | yes |
| sparse | Q3 or feed, page 1 | 8.01 | 29.95 | 35.21 | 50 | yes |
| sparse | Q4 count of Q1 | 2.84 | 3.56 | 12.12 | 100 | yes |
| sparse | Q1 through GatherService | 57.98 | 81.69 | 90.89 | 100 | yes |

The misses there are those stalls: active Q1's p50 is 7.6 ms and its plan is the
one above; the service run's p50 of 84 ms is the access pass and the count it
runs (several statements), which the stalls push past 100 ms at p95. The budgets
are unchanged; the paced run is the gate because a viewer reads one page and then
something else, and a deployment whose database is not CPU throttled would not
need the pacing.

## What EXISTS did before the keyed page

Given `EXISTS` and `ORDER BY created DESC LIMIT 20`, the planner chose a
`Nested Loop` over `Index Scan Backward using idx_item_created` with a
`Memoize` of the follow lookup, in both cohorts:

- active: 652 rows walked, 10 ms (cold: 632 buffer reads);
- sparse: 17,599 rows walked to find 20, 496 ms cold (11,558 reads, 39,000
  buffer hits), because 500 authors of one to three items each post about 950
  items in all among 1,000,000.

The planner cannot tell the two apart: it estimates the follows' share of items
from the average author, about 0.5%, and the sparse cohort's is 0.1%. With
`author_id = ANY(ARRAY(SELECT followed_id ...))` it chose a bitmap scan of the
index for both: 16 ms sparse, 400 ms active (36,452 rows fetched and sorted). A
`LATERAL` per followed author, which a `Limit` bounds, is cheap for both, and
with the partial index below the probes and the count read no heap at all.
Without `WHERE status = 1` in the index the count was a hash join over a sequential
scan of `item`, 720 ms.

## Indexes

| Index | Serves |
|---|---|
| `idx_item_author_published_created` on `item (author_id, created DESC, id DESC) WHERE status = 1` (kernel migration `20261231000200`, built concurrently) | Q1, Q2 (the probes, index only) and Q4 (the count, index only) |
| `bench_follow_key` unique `(follower_id, followed_id)` (test table) | Q1 to Q4: the viewer's keys, and the follow lookup |
| `bench_follow_term_key` unique `(follower_id, term_id)` (test table) | Q3 |
| `bench_item_term_key` unique `(item_id, term_id)`, `bench_item_term_by_term (term_id, item_id)` (test table) | Q3: items by term, term by item |
| `bench_mute_key` unique `(muter_id, muted_id)` (test table) | Q3 |

`idx_item_created` serves Q3 and remains for every other sort by `created`.
