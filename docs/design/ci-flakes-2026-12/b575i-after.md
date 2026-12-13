# B575i: after the fix

The same series as `b575i-before.md`, at 73f28237 (the fix, the shorter
forcing tests, `cache_test`'s weight unchanged so the partition is main's),
on the Mac Studio on 2026-12-12 and 13, against the same private
`postgres:16` and `redis:7`, under the same load (24 busy loop processes from
20:41 on, beside both hunts and the other runs on the Studio; load average 11
to 222, mean 57, on 32 cores). The comment only commit after it changes no
code.

| Series | Runs | Failed | Notes |
| --- | --- | --- | --- |
| The test alone, under load | 20 | 0 | |
| The whole `cache_test` target, `RUST_TEST_THREADS=4`, under load | 20 | 0 | 13 of 13 every time, both forcing tests included |
| The test alone, 24 copies at once, under load | 400 | 0 | run on the first fix commit, a5f929db, whose main test and proxy are the same |
| CI shard 4, `scripts/ci-flake-hunt.sh --runs 20 --shard 4`, two passes a run | 20 | 0 | "No test failed", 509 minutes; the test and both forcing tests ok in all 40 passes |

A first after hunt ran shard 1 at 76d1f534, where a raised weight for
`cache_test` had moved it; that weight was reverted (see `b575i-causes.md`,
"What the forcing tests cost") and the hunt was stopped after three runs and
started again on shard 4. Its three runs, all green, are not counted.

The forcing tests fail with the fix reverted (the file as of the red commit,
2672a805) and pass with it:

```
test nothing_reaches_redis_through_a_cut_once_set_down_returns ... FAILED
test servers_are_in_step_only_once_the_writers_bump_has_landed ... FAILED

thread 'nothing_reaches_redis_through_a_cut_once_set_down_returns' panicked at crates/kernel/tests/cache_test.rs:436:13:
assertion `left == right` failed: a bump sent after set_down returned reached Redis through the cut
  left: Some(2)
 right: Some(1)

thread 'servers_are_in_step_only_once_the_writers_bump_has_landed' panicked at crates/kernel/tests/cache_test.rs:475:9:
assertion `left == right` failed: the servers were taken to be in step before the writer's bump reached Redis
  left: None
 right: Some(1)
```

With the shorter timings (250 ms lag, two second connect delay) the old code
failed both 5 of 5.

The sync forcing test quoted above,
`servers_are_in_step_only_once_the_writers_bump_has_landed`, was later folded
into `a_sync_whose_baseline_failed_does_not_return_early` (see
`b575i-causes.md`), which fails against the old sync with "test did not
panic as expected".
