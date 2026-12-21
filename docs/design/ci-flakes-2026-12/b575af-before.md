# B575af before: `group_conversation_plan_test` times without the fix

The time is the target's one test, `the_inbox_and_the_thread_read_through_indexes`,
as libtest reports it. "Stalled" means the seed's memberships INSERT ran on the
plan that scans `idx_item_tenant_id` per row (`b575af-cause.md`).

## CI, Test shard 3 (pass 1 on a fresh database, pass 2 on the same one)

| Run | Commit | Pass 1 | Pass 2 |
| --- | --- | --- | --- |
| 50555501982 | PR 710 branch 34604cdb | **1540.8 s** | 44.6 s |
| 50575995100 | bg46b branch, without PR 710 | **1475.1 s** | 44.2 s |
| 50577648646 | `main` 476cff10e | **1847.9 s** | 61.6 s |
| 50588667381, attempt 1 | PR 716 bf431522 | **1584.5 s** | 45.4 s |
| 50565933236 | `main` d2a97f8b | 65.4 s | 61.3 s |
| 50586439014 | `main` 5b9adf380 | 68.9 s | 68.6 s |
| 50595952114 | `main` a384785f8 | 62.8 s | 62.9 s |

Every stalled job's PostgreSQL log has `skipping vacuum of "item" --- lock not
available` 3 to 12 s into the target and nothing else until it ends.

## Local, on the Mac Studio

PostgreSQL 16 with pgvector (`ghcr.io/jeremyandrews/ci-mirror/pgvector:pg16`,
CI's image, default configuration, plus slow statement and lock wait logging)
and Redis 7, in containers of this run; four limited to 2 CPUs. Each run
starts from `DROP DATABASE` and `CREATE DATABASE`, as a CI job does.

### The shard

One full `SHARD=3 TOTAL_SHARDS=6 ./scripts/ci-test-shard.sh` pass: 37.97 s.

Then CI shard 3's targets in CI's order, from its own bundle binary, up to and
including this target (the 24 targets before it are what set the statistics
the seed meets; the ones after it cannot matter to it), four lanes at once:

| Lanes | Runs | Times (s) |
| --- | --- | --- |
| first, no diagnostic | 14 | 37.3, 38.6, 38.3, 39.6, 39.1, 38.3, 39.3, 38.4, 37.7, 37.2, **1501.2**, **1387.5**, **stalled, stopped after 1358 s**, **stalled, stopped after 1257 s** |
| with the diagnostic snapshot | 16 | 39.5, 40.4, 50.3, 39.5, 37.9, 38.2, 39.9, 39.7, 39.8, 37.7, 38.3, **1423.5**, **1438.9**, **1425.8**, **1487.8**, **stalled, stopped after 296 s** |

9 of 30 stalled. In the 16 runs with the snapshot, the generic plan of
`group_relationship_same_site`'s lookup just before the memberships INSERT
predicted the outcome every time:

| Plan of the lookup | Runs | Outcome |
| --- | --- | --- |
| Bitmap Index Scan on `idx_item_tenant_id`, filter on `id` | 5 | all stalled |
| Bitmap Index Scan on `item_pkey` | 11 | all 37.7 to 50.3 s |

Each had `item` last analyzed at 4 to 8 rows in about 150 pages, with
290,004 rows in it.

### The target alone

10 runs of this target alone, each on a fresh database: 37.2, 36.8, 36.2,
37.0, 35.9, 35.2, 35.8, 35.9, 45.9, 37.1 s. None stalled: alone on a fresh
database, `item` was never analyzed with a handful of rows before the seed,
so the tie that the shard's earlier targets set up does not arise. A
separate run with `autovacuum = off` took 36.2 s, and one with
`autovacuum_naptime = 1` 36.2 s.
