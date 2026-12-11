# Private groups as message threads: benchmark

Test: `crates/kernel/tests/group_conversation_bench_test.rs`, run with
`cargo test -p trovato-kernel --test group_conversation_bench_test -- --ignored --nocapture`.

## Data set and pod

- PostgreSQL 16.16 (Debian), Redis 7, 8 vCPU and 28 GiB pod, debug build of the test client.
- 200,000 users; 1,000,000 conversations of 2 members; 20 sampled heavy users, each in 2,000 conversations.
- 10 messages per conversation for the heavy users' conversations, 1 elsewhere (1,360,000 messages).
- `last_activity` spread over a year; `VACUUM ANALYZE` after seeding.
- Rows: item 2,360,000, group_relationship 3,360,000 (including the message links), group_stats 1,000,000.
- Seeded in 900 s. Warm, 200 runs per measure.

## Results against budgets

| Measure | n | p50 | p95 | max | Budget p95 | Result |
|---|---|---|---|---|---|---|
| Inbox page 1 of 20, SQL | 200 | 400.82 ms | 502.80 ms | 597.60 ms | 30 ms | FAIL, over by 472.80 ms |
| Inbox page 1 of 20, through GatherService | 200 | 688.10 ms | 802.06 ms | 990.51 ms | 100 ms | FAIL, over by 702.06 ms |
| Thread page 1 of 50, SQL | 200 | 2.31 ms | 9.45 ms | 42.04 ms | 20 ms | pass |
| Access check of one message | 200 | 0.83 ms | 1.07 ms | 35.20 ms | 5 ms | pass |

## Diagnosis of the inbox

- First run, before any index: SQL p95 1690 ms, gather p95 5776 ms. The partial
  index `idx_group_relationship_member (kind, target_id, group_id)` was read in
  full, because PostgreSQL drops `kind = 'member'` (implied by the predicate) from
  the index condition. Migration `0100_group_relationship_active_member_index`
  adds `(target_id, group_id) WHERE kind = 'member' AND state = 'active'`; the
  membership lookup is now an index only scan of 2,000 rows in about 0.3 ms to 18 ms.
- With that index the planner still chose a parallel sequential scan of
  `group_stats` (1,000,000 rows) hashed against the 2,000 memberships: about 570 ms.
- Forcing nested loops and no parallelism (diagnostic): p50 68 ms, p95 108 ms.
  The cost is then per membership: an `item` probe, the group predicate subplan
  (8 buffers) and a `group_stats` probe, for all 2,000 memberships, before the sort
  by `last_activity` can pick 20. A `LIMIT` cannot be pushed under that sort.
- Diagnostic shape, not available through Gather: take the 20 newest memberships
  from `group_relationship` joined to `group_stats` first, then fetch the 20 items,
  no group predicate: execution about 5 ms, p50 7.4 ms, p95 43 ms (p95 dominated by
  cold heavy users in the 20 sampled).
- Memberships being a `group_relationship` row and `last_activity` a `group_stats`
  column, no index can order a user's conversations by activity; the sort needs all
  2,000 joined rows. Hence the budget cannot be met by the shape Gather generates,
  and a precomputed per user inbox is out of scope.

## Verdict

Messages work as a private group: the thread (p95 9.45 ms) and the access check of
one message (p95 1.07 ms) are well inside their budgets at 1,000,000 conversations,
and the behaviour test shows the 2 to 50 member rules hold. The inbox for a user in
2,000 conversations does not meet its budgets: 502.80 ms SQL against 30 ms, and
802.06 ms through `GatherService` against 100 ms. The best shape Gather can emit
is about 70 to 110 ms because it must join and filter all 2,000 memberships before
sorting. The budgets were not raised, and the "Direct messages as private groups"
docs section was therefore not added. Reaching the budget would need the generic
layer to gain either a limit before join strategy (take the top N of the
membership and `group_stats` join, then load items) or a way to skip the group
predicate when the gather is itself membership bound.
