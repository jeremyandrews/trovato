# B575e: before the fix

The test is
`comment_thread_settings_test::a_deep_reply_names_its_parent_without_another_user_read`
(`crates/kernel/tests/comment_thread_settings_test.rs`). Every run here was
made on the Mac Studio on 2026-12-12 at `origin/main` e046af7e, with no change
to the code, against a private `postgres:16` (`max_connections=500`) and
private `redis:7` containers, every run to the end whatever failed.

## The tables

| Runs | What | Failed |
| --- | --- | --- |
| 20 | the whole target, `cargo test -p trovato-kernel --test comment_thread_settings_test`, quiet machine | 0 of 20 |
| 20 | the whole target, while four CI shard 3 runs (below) loaded the machine | **1 of 20** (run 4) |
| 20 | CI shard 3, `SHARD=3 TOTAL_SHARDS=4 ./scripts/ci-test-shard.sh`, four lanes of five, each lane with its own database and Redis | 0 of 20 |
| 20 | the test alone, `-- --exact a_deep_reply_names_its_parent_without_another_user_read` | 0 of 20 |

Shard 3 is the shard that holds the target in the current partition (108
targets, from `PLAN_FILE`). All 20 shard runs passed every target; the named
test ran and passed in each.

Before these, four runs of the whole target with throwaway diagnostics (a
backtrace for every statement that read `users`, which slows each request)
failed in 3 of the 4. Those runs named the missing read
([b575e-causes.md](b575e-causes.md)).

## The failure

Run 4 of the loaded target runs, the same message CI shows:

```
---- a_deep_reply_names_its_parent_without_another_user_read stdout ----

thread 'a_deep_reply_names_its_parent_without_another_user_read' panicked at crates/kernel/tests/comment_thread_settings_test.rs:569:9:
assertion `left == right` failed: the deep reply's page reads no user the first page does not
  left: 4
 right: 3

test result: FAILED. 5 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.34s
```

## Why the rates are low here

The window is the few milliseconds between the test's cache clear and its
measured request's item author lookup, and another test of the same binary
has to render one of its own items inside it. On an idle Studio the six tests
of the target finish in about two seconds and seldom overlap that window; CI
runners, the Coverage build and a loaded machine stretch every request and
make the overlap likelier. In CI it failed in Test shards 1, 2 and 3 and
Coverage shards 1 and 3 between 2026-12-11 and 2026-12-12 (runs 48703338010,
48712290403, 48770087523, 48787740923, 48826724514, 48851018054, 48929885993,
48938797123, 48943541747), in whichever shard held the target at the time.
