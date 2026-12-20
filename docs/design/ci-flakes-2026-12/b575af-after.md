# B575af after: `group_conversation_plan_test` times with the fix

Same machine, images, containers and method as `b575af-before.md`: each run
from `DROP DATABASE` and `CREATE DATABASE`, the shard as CI shard 3's targets
in CI's order up to and including this target, four lanes at once. The
normal time is about 38 s here (the before table's runs that did not stall)
and about 62 s in CI, so 2x is 76 s here.

### The shard

12 runs, with the fix and the diagnostic snapshot (which only logs):

41.2, 41.8, 42.0, 42.0, 42.1, 42.1, 42.2, 42.3, 42.3, 42.6, 42.6, 42.8 s.

None stalled. In all 12 the snapshot just before the memberships INSERT read
`pg_class item reltuples=290004` and planned the trigger's lookup as
`Index Only Scan using idx_item_site_page`, both index conditions on the
index, the same plan as on fully analyzed tables. The plan no longer depends
on what the shard's earlier targets left in `item`'s statistics, so the
coin flip of the before table cannot happen. The two `ANALYZE` statements
add about 4 s to the seed here.

### The target alone

10 runs with the final code (no diagnostic): 39.0, 39.3, 39.4, 38.6, 38.7,
39.0, 38.6, 38.5, 43.5, 38.2 s.

### CI

The pull request's own runs, both passes of Test shard 3 and Coverage shard
3, are quoted in the pull request.
