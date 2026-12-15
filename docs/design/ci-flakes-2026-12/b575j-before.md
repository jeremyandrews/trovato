# B575j: before the fix

The test is
`tenant_isolation_test::a_thousand_sites_cost_no_statement_per_request`
(`crates/kernel/tests/tenant_isolation_test.rs`). Every run here was made on
the Mac Studio on 2026-12-12 and 2026-12-13 at `b08a3fea7`: `origin/main`
`62ea92f3` plus only the commit that makes the assertion print both statement
lists and their difference. Each lane had its own worktree, build directory,
`postgres:16` (`max_connections=500`) and `redis:7` containers, and every run
went to the end whatever failed.

## The tables

| Runs | What | The test failed | Other failures |
| --- | --- | --- | --- |
| 20 | the whole target, `cargo test -p trovato-kernel --test tenant_isolation_test` | 0 of 20 | none (see below) |
| 20 | the test alone, `-- --exact a_thousand_sites_cost_no_statement_per_request` | 0 of 20 | none |
| 20 | CI shard 2, `SHARD=2 TOTAL_SHARDS=4 ./scripts/ci-test-shard.sh`, four lanes (7, 7, 3 and 3 passes), each lane's database reused from pass to pass as CI's second pass reuses it | 0 of 20 | none, every target of the shard passed |
| 12 | the whole target again, while eight shard lanes loaded the machine | 0 of 12 | 1 of 12: `membership_never_reveals_the_networks_accounts` (run 11) |

Shard 2 is the shard that holds `tenant_isolation_test` in the current
partition, the shard both CI failures came from. The thousand sites test ran
and passed in each shard pass, in 13 to 28 s.

The first loop of the whole target ran 23 times in all, in order: runs 1 to
14 passed; runs 15, 16 and 17 failed plugin assignment tests
(`a_network_only_plugin_is_never_offered_to_or_enabled_by_a_site` and three
others, never the thousand sites test) while a second loop had been pointed at
the same database by mistake; runs 18 to 20 passed once it stopped; runs 21,
22 and 23, made alone on that database afterwards, passed. The table counts
runs 1 to 14 and 18 to 23. The thousand sites test passed in all 23.

## BG52b's head

With no failure in these 40 full runs, the same runs at the commit CI first
failed on, BG52b's head `188ba7f18` (its own plugin build, its own containers),
the shard run through that commit's `scripts/ci-test-shard.sh` and its shard
bundle:

| Runs | What | The test failed | Other failures |
| --- | --- | --- | --- |
| 20 | the whole target | 0 of 20 | none |
| 10 | CI shard 2, two lanes of five passes | 0 of 10 | none |

It did not fail there either.

`membership_never_reveals_the_networks_accounts` compares the median time to
add a known and an unknown name to a site (an account enumeration check); it
failed once on timing under load, with the code before this change. It is a
separate flaky test, named here and left alone.

## Why it did not fail here

The failure needs a neighbour's write, generation bump or group type to cover
most of one site's twenty samples while missing the other site's
([b575j-causes.md](b575j-causes.md)). On the Studio the samples are short (30
to 270 ms) and the neighbours' bursts seldom line up with them; an instrumented
run saw bursts covering five of one page's twenty samples, on the single site's
page, which the test does not compare. CI's runners are slower and the
failures came only there, twice, in shard 2's second pass:

| Run | Commit | First pass | Second pass |
| --- | --- | --- | --- |
| 48938797123, job 150518479246 | BG52b's branch, `188ba7f18` | ok | FAILED, 15 against 14 |
| 48962229867, job 150593838837 | main, BG54a merge `e046af7e` | ok | FAILED, 15 against 14 |

So the deterministic reproduction is the forcing test,
`a_neighbours_cache_clears_never_reach_the_thousand_sites_measurement`, which
stands in a neighbour for the whole measurement instead of waiting for one to
line up. It fails on the code before the fix
([b575j-causes.md](b575j-causes.md#the-proof)).
