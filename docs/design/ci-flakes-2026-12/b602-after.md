# B602: after the fix

On the Mac Studio, 2026-12-14, against a private `postgres:16` and `redis:7`,
the branch built on `origin/main` 0e1ad0e1.

## Leaker then reader, 20 times

The same series as `b602-before.md` (one database, never stopping, the
leaker's rows cleared before each iteration), with this branch's
`admin_i18n_test` binary and templates.

| Leaker | Runs | Rows left by the leaker each run | Reader failed |
| --- | --- | --- | --- |
| as at 76d1f534 (no cleanup) | 20 | 2 | 0 |
| as on `main` (cleanup since #607) | 20 | 0 | 0 |

The first row is the forcing run: the leaker still leaves its two AI switch
rows every time, and the reader no longer reads them, nor would fail on them.

## The shard that failed in CI, 20 times

The targets of CI run 49012543490's shard 3, as its log lists them, through
`scripts/ci-flake-hunt.sh` (which runs `scripts/ci-test-shard.sh` with the
bundle and `RUST_TEST_THREADS=4`, twice against one database that starts
empty, a fresh database each run), with `TOTAL_SHARDS=1` and one `--filter`
per target, so the shard runs exactly those targets in the order CI ran them.
105 of its 108 targets: `trovato-mcp ai_switch_test` and `stage_tools_test`
left with the MCP crate (#603) and `vector_store_test` with #605. The
partition itself cannot be rebuilt with that run's weights, because the target
list has changed since (`WEIGHTS` set to 76d1f534's weights file gives a
different shard 3).

| Series | Revision | Runs | Passes | Failed | Minutes |
| --- | --- | --- | --- | --- | --- |
| CI shard 3 of 49012543490, 105 targets, final code | 35f95b93 | 20 | 40 | **0** ("No test failed") | 81 (four lanes of 5) |
| the same, while the branch moved | b224efae at the end | 20 | 40 | 0 | 247 |

The final series ran at one revision, this branch merged with `origin/main`
35c3178e: four checkouts of 35f95b93, each with its own target directory,
Redis and hunt database, 5 runs each at once:

```sh
TOTAL_SHARDS=1 ./scripts/ci-flake-hunt.sh --runs 5 --shard 1 \
  --filter access_administration_pages_test ... --filter zero_downtime_test
```

with one `--filter` per target in `b602-before.md`'s list that still exists.
`admin_i18n_test` (all 8 tests, `the_comment_reply_bar_is_translated`
included) and the leaker ran and passed in all 40 passes.

In the earlier series, `admin_i18n_test` and the leaker
`text_translate_slot_test` ran in all 40 passes, and `every_admin_page_passes_all_its_interface_text_through_the_translation_function`,
`the_ai_switch_hides_the_built_in_action_and_stops_the_call` and
`the_site_log_prints_every_context_value_as_escaped_data` passed in all 40.
The hunt rebuilt the tests before each pass from the working tree, which moved
on during it: passes 1 to 13 ran the earlier commits of this branch (the same
site log fix, before the null case, the queue runner lock and the comment
reply bar), passes 14 to 40 the final code, where
`the_comment_reply_bar_is_translated` passed all 27 times.

## A database the full suite had filled

`cargo test --all` against one database, then `admin_i18n_test` against it
(578 items, 2,036 accounts left). First, before the comment reply bar fix:
the front-end crawl failed on "Replying to comment" and "Cancel" on items
`language_navigation_test` had left behind (see `b602-causes.md`). After the
fix all 8 tests of the target passed on the same database.

The rest of that full suite run: the failures are the ones known on a long
lived local database and on `main` (each rerun alone): `LengthLimitError` in
`form_pipeline_test`, `permission_grid_save_test` and `roles_admin_test`;
`PoolTimedOut` and the migration lock in `plugin_write_seam_test`,
`redirect_query_match_test`, `redirect_under_user_test` and
`webhooks_delivery_test`; `tenant_isolation_test`'s blog redirect leak. The
run overlapped the hunt, whose generated `ci_shard_bundle_1` target it also
built and ran, which accounts for that target's failures.

## The flake gate

`./scripts/flake-gate.sh` on the final code: every selected test (10, in
`admin_i18n_test` and `admin_reports_test`) passed 20 of 20 runs in both
lanes. CI's first Flake gate run (49193772831) failed the neighbour
`the_queue_runner_is_set_on_the_cron_report` in run 1, lane B; see
`b602-causes.md`. With the lock the Flake gate passed in CI (49198302357,
49201227090).
