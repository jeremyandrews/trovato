# B575j: after the fix

Every run here was made on the Mac Studio on 2026-12-13 at `9ab5c4db6`, the
fix ([b575j-causes.md](b575j-causes.md)), in the same setup as
[b575j-before.md](b575j-before.md): each lane with its own worktree, build
directory, `postgres:16` (`max_connections=500`) and `redis:7` containers, and
every run to the end whatever failed.

## The tables

| Runs | What | The test failed | The forcing test failed | Other failures |
| --- | --- | --- | --- | --- |
| 20 | the whole target, `cargo test -p trovato-kernel --test tenant_isolation_test` | 0 of 20 | 0 of 20 | 2 of 20: `membership_never_reveals_the_networks_accounts` (runs 6 and 18) |
| 20 | the test alone, `-- --exact a_thousand_blogs_cost_no_statement_per_request` | 0 of 20 | not run | none |
| 20 | CI shard 2, `SHARD=2 TOTAL_SHARDS=4 ./scripts/ci-test-shard.sh`, four lanes of five passes, each lane's database reused from pass to pass | 0 of 20 | 0 of 20 | none, every target of the shard passed |

Against the same tables before the fix:

| What | Before, the test failed | After, the test failed |
| --- | --- | --- |
| the whole target, 20 runs | 0 of 20 | 0 of 20 |
| the test alone, 20 runs | 0 of 20 | 0 of 20 |
| CI shard 2, 20 passes | 0 of 20 | 0 of 20 |
| CI, shard 2's second pass | 2 failures (runs 48938797123 and 48962229867) | green on the branch: runs 49039357701 and 49040950129 |
| the forcing test, fix taken out | fails every run | passes every run |

The failure never showed on the Studio without help, before or after; the
forcing test is what tells the two apart.

`membership_never_reveals_the_networks_accounts` is a timing comparison (the
median time to add a known and an unknown name to a blog) that fails under
load: `median add took 212.644083ms for a known name, 42.438709ms for an
unknown one` in run 6. It failed once in 12 runs on the code before this
change under the same load ([b575j-before.md](b575j-before.md)). It is a
separate flaky test, named here and left alone.

In CI shard 2 at `9ab5c4db6` the thousand blogs test took about 7 s and the
forcing test about the same, in both passes; on the Studio's loaded shard
lanes 15 to 28 s, inside the 30 s per test budget.

## The fix taken out

In a copy of `9ab5c4db6` with the fix taken out by hand (the commits no
longer revert cleanly under the forcing test's last change): `CONFIG_MENUS`
back to 64 entries, the measurement back in the binary's own process on the
shared Redis, and its posts back on the shared fixture item type. The
forcing test and the unit tests are unchanged:

```
test menu::navigation::tests::the_menu_cache_holds_every_blog_of_a_thousand_blog_network ... FAILED
test menu::navigation::tests::a_blog_first_read_after_busier_blogs_keeps_its_menus_cached ... FAILED
assertion `left == right` failed: 936 of 1,000 blogs lost their cached menus to the others'
assertion `left == right` failed: the new blog's menus were loaded 21 times in 21 reads, not once
test a_neighbours_cache_clears_never_reach_the_thousand_blogs_measurement ... FAILED
the warm single site item page read its menus again, so a neighbour's cache clear reached the measurement: [
```

The forcing test failed in all 10 runs of that copy. In the first of them
the thousand blogs test, run beside it, failed too, at the assertion that the
last blog runs the first blog's statements: the CI failure, with a neighbour
clearing caches beside it. It passed in the other nine. With the fix both pass
in every run above.
