# B575af after: `group_conversation_plan_test` times with the fix

Same machine, images, containers and method as `b575af-before.md`: each run
from `DROP DATABASE` and `CREATE DATABASE`, the shard as CI shard 3's targets
in CI's order up to and including this target, four lanes at once. The
normal time is about 38 s here (the before table's runs that did not stall)
and about 62 s in CI, so 2x is 76 s here.

### The shard up to the target, final code (before the last merge of `main`)

12 runs: 37.6, 38.5, 39.0, 38.7, 39.0, 39.8, 38.7, 39.8, 39.1, 38.1, 38.8,
40.0 s. None stalled.

### The complete shard, both passes, final code

10 complete runs of CI shard 3 as CI's Test job runs it, after the last
merge of `main`: the targets built once (`PREBUILD`), then each run on a
fresh database of its own, pass 1 and pass 2 on that one database
(`PREBUILT`, `SHARD=3`), four lanes at once with a PostgreSQL, Redis and
MinIO each. Every target of the shard passed in all 20 passes.

| Run | Pass 1 shard | Pass 2 shard | Target pass 1 | Target pass 2 |
|---|---|---|---|---|
| 1 | 312 s | 285 s | 38.6 s | 37.9 s |
| 2 | 277 s | 270 s | 37.5 s | 37.7 s |
| 3 | 277 s | 275 s | 37.6 s | 38.1 s |
| 4 | 312 s | 290 s | 40.2 s | 38.1 s |
| 5 | 282 s | 281 s | 36.2 s | 37.6 s |
| 6 | 276 s | 276 s | 37.9 s | 38.8 s |
| 7 | 312 s | 290 s | 38.1 s | 38.1 s |
| 8 | 282 s | 281 s | 36.4 s | 37.0 s |
| 9 | 311 s | 291 s | 38.2 s | 38.6 s |
| 10 | 281 s | 274 s | 36.7 s | 37.3 s |

### The shard, with the diagnostic snapshot

12 earlier runs of the fix (then also analyzing `users`, since dropped) with
the snapshot of the before table, which only logs: 41.2 to 42.8 s, none
stalled. In all 12 the snapshot just before the memberships INSERT read
`pg_class item reltuples=290004` and planned the trigger's lookup as
`Index Only Scan using idx_item_site_page`, both index conditions on the
index, the plan of fully analyzed tables. The plan no longer depends on
what the shard's earlier targets left in `item`'s statistics, so the coin
flip of the before table cannot happen.

### The target alone, final code

10 runs: 39.7, 38.1, 36.8, 37.0, 36.7, 38.1, 38.3, 38.1, 37.6, 37.9 s.

### CI

The pull request's own runs, both passes of Test shard 3 and Coverage shard
3, are quoted in the pull request.
