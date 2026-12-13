# B575i: before the fix

The test is
`cache_test::a_bump_that_fails_while_redis_is_unreachable_arrives_after_reconnect`
(`crates/kernel/tests/cache_test.rs`). Every run below was made on the Mac
Studio on 2026-12-12 and 13, at `origin/main` f9bd43cd, against a private
`postgres:16` and `redis:7`. The test was instrumented for the whole series:
it read the items counter in Redis directly just before the cut and just
before the failing assertion, and printed both with every kind the other
server cleared. The instrumentation only read Redis.

Load: up to 2026-12-12 19:51, 32 busy loop processes beside the runs; from
20:41 on, 24, beside both flake hunts and the other runs on the Studio. The
load average, sampled every five minutes over the hunts, ran from 11 to 222,
mean 57, on 32 cores.

| Series | Runs | Failed | Notes |
| --- | --- | --- | --- |
| The test alone, no added load | 20 | 0 | counter 1 before and after the cut every time, nothing cleared |
| The test alone, under load | 20 | 0 | the same |
| The whole `cache_test` target, `RUST_TEST_THREADS=4`, under load | 20 | 0 | 11 of 11 every time |
| The test alone, 24 copies at once, under load | 400 | 0 | the same |
| CI shard 4 (the shard that holds `cache_test` at f9bd43cd), `scripts/ci-flake-hunt.sh --runs 20 --shard 4`, two passes a run | 20 | 0 | "No test failed", 559 minutes |

It never failed on its own in 480 runs and 40 shard passes. The Studio runs
the relay's task on time, so the race needs help to show here; how it was
made to fail, and why, is in `b575i-causes.md`. In short: a relay that
noticed the cut one timer tick (about a millisecond) late made the test fail
in **14 of 20** runs alone, 9 of them with the CI message:

```
the other server cleared something while the writer was cut off
```

and the other 5 with "the bump sent while Redis was cut off did not fail into
an owed bump".
