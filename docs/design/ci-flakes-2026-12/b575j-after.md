# B575j: after the fix

Every run here was made on the Mac Studio on 2026-12-13 at `8eb347c20`, the
fix ([b575j-causes.md](b575j-causes.md)) with `origin/main` `140db0748`
merged, in the same setup as [b575j-before.md](b575j-before.md): each lane
with its own worktree, build directory, `postgres:16` (`max_connections=500`)
and `redis:7` containers, and every run to the end whatever failed.

## The tables

| Runs | What | The test failed | The forcing test failed | Other failures |
| --- | --- | --- | --- | --- |
| 20 | the whole target, `cargo test -p trovato-kernel --test tenant_isolation_test` | 0 of 20 | 0 of 20 | none |
| 20 | the test alone, `-- --exact a_thousand_blogs_cost_no_statement_per_request` | 0 of 20 | not run | none |
| 20 | CI shard 2, `SHARD=2 TOTAL_SHARDS=4 ./scripts/ci-test-shard.sh`, four lanes of five passes, each lane's database reused from pass to pass | 0 of 20 | 0 of 20 | 1 of 20: `zz_operator_cli_test::the_installer_site_step_signs_in_another_session_under_the_lockout` (below) |

Against the same tables before the fix:

| What | Before, the test failed | After, the test failed |
| --- | --- | --- |
| the whole target, 20 runs | 0 of 20 | 0 of 20 |
| the test alone, 20 runs | 0 of 20 | 0 of 20 |
| CI shard 2, 20 passes | 0 of 20 | 0 of 20 |
| BG52b's head `188ba7f18`: target 20, shard 10 | 0 of 30 | not applicable |
| CI, shard 2's second pass | 2 failures (runs 48938797123 and 48962229867) | green on the branch's heads |
| the forcing test, fix taken out | fails every run | passes every run |

The failure never showed on the Studio without help, before or after; the
forcing test is what tells the two apart.

In the shard lanes the thousand blogs test took 5.6 to 7.2 s, and the forcing
test about the same, inside the 30 s per test budget.

The one other failure was a lane's `trovato serve` failing to start: `Error:
failed to bind to address ... Address already in use (os error 48)`. The
test takes a free port by binding port 0 and letting it go, and with seven
lanes of this run on the machine something else took the port
first. It is not this change; it is named here and left alone.

An earlier round of these runs, at `9ab5c4db6`, saw
`membership_never_reveals_the_networks_accounts` (a timing comparison: the
median time to add a known and an unknown name to a blog) fail in 2 of 20
whole target runs under the same load, against 1 of 12 before the change; at
`8eb347c20` it passed in all 20. It is a separate flaky test, left alone.

## The fix taken out

In a copy of `8eb347c20` with the fix taken out by hand (the commits no
longer revert cleanly under later changes): `CONFIG_MENUS` back to 64
entries counted as entries, the measurement back in the binary's own process
on the shared Redis, and its posts back on the shared fixture item type. The
tests are unchanged:

```
test menu::navigation::tests::a_blog_first_read_after_busier_blogs_keeps_its_menus_cached ... FAILED
test menu::navigation::tests::the_menu_cache_holds_every_blog_of_a_thousand_blog_network ... FAILED
test menu::navigation::tests::the_menu_cache_is_bounded_by_what_its_menus_hold ... FAILED
assertion `left == right` failed: the new blog's menus were loaded 21 times in 21 reads, not once
assertion `left == right` failed: 936 of 1,000 blogs lost their cached menus to the others'
the cache holds 20 of the twenty large menu sets
```

Run together, the forcing test and the thousand blogs test both failed in 3 of
3 runs. The thousand blogs test now names what the last blog did not run:

```
assertion `left == right` failed: the statements do not grow with the number of blogs: ...
only on the last: []; only on the first: [
    "select gc.target_id as item_id, g.type as group_type, false as is_self, ... from group_relationship gc join item g on g.id = gc.group_id ...",
    "select id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed from menu_link where stage_id = $? and tenant_id = ?::uuid order by menu_name asc, weight asc, title asc",
]
  left: 11
 right: 12
```

The neighbour's group type and its menu clears reached the first blog's
samples and not the last's: the CI failure, both of its statements named.
With only the private Redis taken out, see
[b575j-causes.md](b575j-causes.md#the-proof). With the fix every run above
passes.
