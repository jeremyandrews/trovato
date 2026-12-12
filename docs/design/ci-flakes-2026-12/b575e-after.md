# B575e: after the fix

The same runs as [b575e-before.md](b575e-before.md), on the Mac Studio on
2026-12-12, at the fix (commit 61ceb445b on this branch, the test file as it
merges), against the same private `postgres:16` and `redis:7` containers,
every run to the end whatever failed.

## The tables

| Runs | What | Before | After |
| --- | --- | --- | --- |
| 20 | the whole target, quiet machine | 0 of 20 | 0 of 20 |
| 20 | the whole target, while four CI shard 3 runs loaded the machine | **1 of 20** | 0 of 20 |
| 20 (22 after) | CI shard 3, `SHARD=3 TOTAL_SHARDS=4 ./scripts/ci-test-shard.sh`, lanes with their own database and Redis | 0 of 20 | 0 failures of the test in 22 invocations: 20 exited 0; 2 exited 1 with no failing test (below); the named test ran in 21 and passed in all 21 |
| 20 | the test alone | 0 of 20 | 0 of 20 |

The target now has seven tests; the new one,
`a_neighbours_user_lookup_leaves_the_count_alone`, passed in every run above
that ran it.

## The shard runs

22 shard runs were started for the after column, in four lanes of five and
then two more one at a time. Two of the lane runs ended with exit 1 and no
failing test: the lanes shared one `CARGO_TARGET_DIR`, and with it the
generated bundle source under `ci-bundle/3/`. In one (lane 7, run 3) another
lane's build moved `next.rs` away first
(`mv: .../ci-bundle/3/next.rs: No such file or directory`) and nothing ran;
in the other (lane 6, run 3) every test passed, the named one included, and
the script then reported `target trovato-kernel::ai_cost_pricing_test ran but
reported no time`, most likely the same sharing (the two runs ended within
seconds of each other). Neither is a test result. Both are counted above, and
two more runs, made one at a time, bring the clean shard runs to 20. In all 22
invocations no test failed.

## The forcing test

`a_neighbours_user_lookup_leaves_the_count_alone`, with the item's author set
back to `Uuid::nil()` (the fix reverted) and then restored:

```
thread 'a_neighbours_user_lookup_leaves_the_count_alone' panicked at crates/kernel/tests/comment_thread_settings_test.rs:678:13:
  left: 3
 right: 4
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 6 filtered out; finished in 1.72s

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 1.74s
```

## Recheck at e1e3f37de

The fixture was then simplified (the item's owner is an account with no
session or role) and the forcing test now asserts its own setup: the
anonymous account exists, so the neighbour's lookup really caches it, and a
cold page reads users at all. Everything was run again at that commit, every
run to the end:

| Runs | What | Failed |
| --- | --- | --- |
| 20 | the whole target, while four shard runs compiled | 0 of 20 |
| 20 | the test alone | 0 of 20 |
| 20 | CI shard 3, four lanes of five, each lane with its own database, Redis and `CARGO_TARGET_DIR` | the named test 0 of 20, the forcing test 0 of 20 |

Two of those 20 shard invocations (lane 1 run 3 and lane 4 run 3, at the
same moment) exited 1 in another test,
`e2e_invocation_test::caller_gate_rejects_undeclared_plugin_api_at_load`.
It writes a fixed path under the temporary directory
(`trovato_e2e_bystander_gate`), which two lanes on one machine share; one lane
found the file missing and the other found it half written. CI gives each
shard a runner of its own. The named test passed in both of those
invocations.

With the fix reverted at this commit the forcing test fails as before:

```
thread 'a_neighbours_user_lookup_leaves_the_count_alone' panicked at crates/kernel/tests/comment_thread_settings_test.rs:678:13:
  left: 3
 right: 4
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 6 filtered out; finished in 1.83s
```
