# Fast test runs for agents (B274)

Every number on this page comes from runs made in this task's sessions on one
pod, with four exceptions named where they appear: the times of an app start on
CI (B575ci), the `config_storage_test` pool timeout output (the first run, on the tree before the fix), the 20 minute
redirect inner loop timing (an earlier session), and the cache generation
probe below (this session). The pod:
8 vCPU (`DO-Premium-AMD`), 31 GiB RAM, a 387 GiB work disk, PostgreSQL 16
(`max_connections = 100`) and Redis 7 as sidecars shared by everything in the
pod, `rustc 1.96.0` (the pinned toolchain; it links with its default `lld`, and
there is no `.cargo/config.toml`), `redis-cli` present. Branch point
`32af544f` (`origin/main` at the start of the run), version 0.106.0. The pod
has no `/usr/bin/time`, `bc` or `xxd`, so wall time is `date` before and after
and memory is the peak of `free -m`'s "used" column sampled every 5 s.

The suite is larger than the problem statement's: 337 integration test
binaries (336 in `trovato-kernel`, plus `search-index` and
`pagefind-harness`), about 8,200 tests.

## What shipped, what did not

| | Shipped |
|---|---|
| `scripts/test-changed.sh` | The inner loop: only the tests a change touches. |
| `scripts/test-all.sh` | The final run: the integration binaries in 3 parallel lanes, unit and doc tests beside them. |
| `scripts/ci-build-plugins.sh` | Existing script, reused: builds the WASM fixture plugins once per checkout, the one list CI also uses (B235). |
| `config_storage_test` + pool sizes | The root cause of its pool timeouts, fixed. |

| | Not kept |
|---|---|
| WASM compilation cache for tests | Measured, saved nothing a run can see. Reverted. |
| Integration targets under nextest | Not tried, see "Cuts not made". |
| Fewer test binaries | Not tried: it is the largest remaining sink (see "What is left"). |
| Template database | Not needed then: migrations were not a measurable share. Shipped since (B686, "What B686 changed"). |

## Baseline

### Plugin build

`./scripts/ci-build-plugins.sh` took 2 m 06 s on a partly warm `target/`
(the pod started with 8.7 GB in it). 40 `.wasm` files.

### Cold

After `cargo clean`:

```
cargo test --all --no-run --timings
```

This ran as two commands, because the first stopped after 1558 s on a compile
error in the merged tree (a test from `main` that `config_storage_test`'s
conversion had not reached yet) and had to be restarted: 1558 s + 782 s =
2340 s (39 min), of which the restart repeated about 10 minutes of kernel
compilation, so a clean cold build is a little under 39 min. Peak memory
15.6 GB (sampled). `du -sh target`: **67 GB**.

```
RUST_TEST_THREADS=3 cargo test --all --no-fail-fast
```

**2566 s (42.8 min)**, peak memory 2.5 GB. Two failures, both on a clean
`main` as well (see "Pre-existing failures").

### Warm cycle, the number the stop rule uses

`touch crates/kernel/src/lib.rs`, then `RUST_TEST_THREADS=3 cargo test --all
--no-fail-fast`, rebuild plus run: **4451 s (74.2 min)**, same two failures.

The rebuild alone (`touch`, `cargo test --workspace --no-run`) took **1993 s
(33 min)**, so a warm cycle is 45 percent building and linking 337 test
binaries (each links the whole kernel: 67 GB of `target`) and 55 percent running
them one after another.

### Where the run time goes

Summing each binary's own `finished in` over the serial run gives 2187 s of
the 2460 s run, so the tests' own time is 89 percent of it. The slowest binaries
(warm baseline, `RUST_TEST_THREADS=3`):

| Binary | Seconds |
|---|---|
| `field_index_test` | 347 |
| `incremental` (`search-index`) | 143 |
| `zz_operator_cli_test` | 99 |
| `config_import_test` | 66 |
| `zero_downtime_test` | 62 |
| `performance_test` | 57 |
| `edge_cache_test` | 45 |
| `access_agreement_test` | 35 |
| `plugin_queue_v2_test` | 32 |
| `zz_stage_review_test` | 22 |

`field_index_test` copies a scratch database seeded with 12,000 items for each
of its tests; CI's own `.config/slow-tests.txt` records 69 to 126 s of wall time
for it there, and it takes 340 to 620 s on this pod, whose PostgreSQL is a
sidecar shared with everything else. The 20 slowest tests of one 3 lane run are
in "Slowest tests".

### One app start

These are the numbers from before B686, which about halved them ("What B686
changed" below).

An app start is most of a small target. On CI's hosted runners, with four
cores, the start of `shared_app()` took a median of 1.35 s over 358 starts, each
in a process that starts one app (run 52867848495, 2026-12-31, B575ci). Three
ordinary targets of the same run:

| Target | App start | The whole process |
|---|---|---|
| `gather_pager_test` | 1.29 s | 1.63 s |
| `gather_current_item_test` | 1.40 s | 1.65 s |
| `gather_translation_overlay_test` | 1.45 s | 1.59 s |

The parts, medians over the 358 starts:

| Part | Milliseconds |
|---|---|
| Opening the fixture's 25 connections (`pool warm`) | 587 |
| Reading and parsing the templates | 357 |
| Hashing the static files | 56 |
| Permissions, admin navigation and tools | 49 |
| Registering the tools | 43 |
| Creating the SQL functions | 41 |
| Redis, limits and services | 34 |
| Checking the migrations | 32 |
| Seeding the languages | 28 |
| The kernel's own pool | 26 |
| Router | 20 |
| Everything else, each under 15 ms | about 75 |

Compiling the plugins is not in the list, because an app compiles only the
plugins the database has enabled, and for most targets that is none. An app that
starts with the in tree plugins enabled spends about 2 s more on it. The first
start on an empty database also applies the migrations, about 3 s.

This record used to say that a start is at most 0.3 s, about 100 s for the
suite. That came from one target on this pod and did not hold on CI. "Groups of
small targets" in `docs/testing-ci.md` is what CI does about it.

### Sinks, ranked

For the 4451 s warm cycle:

| Sink | Seconds | Share |
|---|---|---|
| Building and linking the test binaries | 1993 | 45% |
| Running binaries one after another: the tests' own time | about 2190 | 49% |
| of which `field_index_test` alone | 347 | 8% |
| App starts (on this pod, an upper bound from one target; CI is slower, "One app start" above) | about 100 | 2% |
| Process start, binaries' output, the remainder | about 270 | 6% |
| Pool timeouts and failures | 0 (the two failures are not timeouts) | 0% |

Computed rather than measured separately: fixed sleeps and Argon2. The 15 calls
of `settle_cache_generations` are 11 s of sleep if every one runs, and Argon2 at
about 0.4 s for 466 test users and logins is 186 CPU seconds spread over parallel
tests; neither is above 4 percent of anything. `generation::SETTLE` and the
Argon2 parameters are product behaviour and were not touched.

## The `config_storage_test` pool exhaustion

`TestApp::build` gave every app a pool of 25 and pre-warmed all 25. The shared
app is one per binary and legitimately serves many tests at once, but 46 test
files also build apps of their own (`TestApp::new`, `with_config`, `for_site`,
`with_rate_limits`), and `config_storage_test` built one **per test**. With
libtest's default of one thread per CPU, eight at once asked Postgres for 200
connections against its 100, and the tests failed on the pool timeout.
`scripts/ci-test-shard.sh` hides this by pinning `RUST_TEST_THREADS=4`.

The fix: an app built directly gets a pool of 5 (`DIRECT_POOL_SIZE`), the shared
app keeps 25 (`SHARED_POOL_SIZE`), an explicit `DATABASE_MAX_CONNECTIONS` still
wins, and `config_storage_test`'s tests (12 now, one arrived from `main`) use
`shared_app()` and `run_test` like 159 other files.

Reproduced on `main` before the change, `DATABASE_MAX_CONNECTIONS` unset, a
fresh database:

```
$ RUST_TEST_THREADS=16 cargo test -p trovato-kernel --test config_storage_test
running 11 tests
test config_storage_category_crud ... FAILED
test config_export_carries_tag_slug ... FAILED
test config_revision_schema_tables_exist ... FAILED
...
failed to save category: failed to check category existence
Caused by:
    pool timed out while waiting for an open connection
test result: FAILED. 8 passed; 3 failed; 0 ignored; 0 measured; 0 filtered out; finished in 49.75s
```

That output is from the first run of this task (its tree at `4ed2d21`, which
`main` still matches for this file's apps: every test built its own app). On
the branch the same command passes (11 tests there, finished in 2.86 s). It
was not rerun on this tree: the revert check needs the old fixture back in
`crates/kernel-test-common`, and a rebuild of the 337 binaries to check it costs
33 minutes.

## `scripts/test-all.sh`

1. Builds every test binary once (`cargo test --workspace --no-run
   --message-format=json`), which also gives each binary's path.
2. Asks `scripts/ci-test-shard.sh` which targets are whose (`PLAN_FILE`, a hook
   CI never sets), so a lane is exactly a CI shard and there is one copy of the
   partition. `cluster_test` is left out, as there. After a run it keeps its
   per-target times in `target/test-all-weights.txt` and partitions by them next
   time: CI's weights say 71 s for `field_index_test`, this pod says 500.
3. Gives each lane its own database (`<name>_lane<k>`, created when missing, and
   migrated by the fixture) and its own Redis database index (`/<k>`).
   The kernel keeps its cache generation counters in the Redis hash `cache:gen`
   of the database the URL names, and a bump is an `HINCRBY` on it
   (`generation.rs`). Probed with that same command: `redis-cli -n 1 HINCRBY
   cache:gen probe 1` returns 1, and `redis-cli -n 2 HGET cache:gen probe`
   returns nothing. That is the Redis operation, not a full second app run
   observing a bump through Trovato; the lanes were not instrumented further.
4. Runs the lanes at once, each running its binaries one after another with
   `RUST_TEST_THREADS=4` and the working directory, `CARGO_MANIFEST_DIR` and
   `RUSTC_BOOTSTRAP=1` cargo would give, timed by `scripts/ci-test-timings.awk`.
5. Sets `DATABASE_MAX_CONNECTIONS` per lane when the fixture's defaults would
   leave fewer than 10 of the server's connections free: with 3 lanes, 6.
6. Runs the unit tests under `cargo nextest run --workspace --lib --bins` and
   the doc tests beside the lanes (130 to 180 s, hidden inside the lanes' time;
   run after them it would add that).
7. Prints per lane wall time, the 10 slowest binaries and the total, and exits 1
   if any binary failed. `--lanes 1` is one lane on `$DATABASE_URL`.

### Lane counts tried

Each is a full run on the same built binaries, after the first 3 lane run left
its times for the partition to use (the first 3 lane run partitioned by CI's
weights).

| Lanes | Wall (run) | Extra failed binaries |
|---|---|---|
| serial, `RUST_TEST_THREADS=3` (baseline) | 2566 cold, 2460 warm | 0 |
| 2 | 1814 | 2 (`client_ip_storage_test`, `edge_cache_test`: pool timeouts) |
| 3, CI weights | 1333 | 0 |
| 3, this pod's weights | 1383 | 1 (`import_job_test`) |
| 3, this pod's weights, second pass | 1334 | 2 (`rate_limit_roles_test`, `edge_cache_test`: pool timeouts) |
| 4 | 1207 | 11 (pool timeouts, `timer_test` timing) |
| 1 (single database, `$DATABASE_URL`, 4 threads; `clippy` and `cargo doc` ran beside it) | 2774 | 1 (`integration_test::e2e_admin_list_users`, below) |

Every run besides these also failed `field_index_test`, which also
fails on a clean `main` here.

The pattern is the earlier session's finding again: the lanes share one
PostgreSQL and one 8 vCPU machine, and the failures that appear are pool
timeouts and timing windows, not logic errors; 4 lanes at 4 connections a pool
is clearly past what the pod bears. 3 lanes is the fastest count that fails
nothing the baseline does not, in one of its two runs. 2 lanes is slower and
flaked as well, so it is not safer, only slower. Choose 3. `--lanes 1` remains
for the single database run.

The three lane runs after the first changed the order of the lanes' content, and
their times vary by about 10 percent for it; no two lane counts here are within
5 percent, so there is no tie to break.

### Warm cycle after

`touch`ed kernel (here: reverting the cache option, which changes
`crates/kernel/src`), then `./scripts/test-all.sh --lanes 3`: build
2164 s, lanes 1383 s, **3547 s (59 min)**, against 4451 s: **20.3 percent**
faster. The run alone is 1383 s against 2460 s, 44 percent faster; the build is
now 61 percent of the cycle.

## Cuts

| Cut | Result | Kept |
|---|---|---|
| `test-all.sh`, 3 lanes | warm cycle 4451 s to 3547 s (20.3%); run 2460 s to 1383 s | yes |
| WASM compilation cache (wasmtime's `Cache`, off unless a directory is set; the fixture set `target/wasm-cache`) | `front_page_test` process 8.6, 9.3, 9.5 s without it, 9.1, 9.5, 9.1 s with it; a one test process 285 to 335 ms without, 303 to 500 ms with. No measurable gain, upper bound 100 s of app starts anyway | no, reverted |
| `config_storage_test` and the pool sizes | not a speed cut; removes the pool timeouts | yes |
| Unit and doc tests beside the lanes, not after | saves their 130 to 180 s | yes |

## Cuts not made, and why

- **Integration targets under nextest.** Only worth trying once an app start is
  cheap. It is not (1.35 s on CI, "One app start" above), so one process per test
  would pay it per test and lose, as the comment in `ci-test-shard.sh` records.
  Not rerun; the number above is the reason.
- **Fewer test binaries (step 16).** Building and linking is 61 percent of the
  warm cycle after `test-all.sh`, over the 30 percent bar, so this is the next
  cut. It was not done: folding 337 files is a large change whose races between
  files that now share a process each need their own fix, and the run's time
  went to measuring (the cold and warm builds are 40 minutes each). A smaller
  untried cut for the same sink: `debug = "line-tables-only"` in the dev
  profile shrinks the 180 MB binaries and their link time; it touches
  `Cargo.toml`, which the task leaves to another run.
- **A migrated template database.** Migrations are checked once per binary and
  the check is about 0.03 s of the app start, so they cannot be 5 percent of
  anything. (True of the shared database. Not of the scratch databases: by
  2026-12-31 some fifty targets applied every migration to an empty one, many
  once for each test. See "What B686 changed".)

## What B686 changed

The suite had grown to 5,800 to 6,300 s of normalized test time over both
passes. Measured on CI on 2027-01-01, three runs of both passes with `main` and
the branch one after the other on the same runners, each shard on the scale of
`main`'s weights:

| Run | `main` | With B686 | Longest shard, wall time, `main` | With B686 |
|---|---|---|---|---|
| 53076735767 | 6,447 s | 4,087 s | 1,560 s | 1,006 s |
| 53076756030 | 6,388 s | 4,088 s | 1,505 s | 972 s |
| 53076776527 | 6,638 s | 4,023 s | 1,693 s | 986 s |

The longest shard was 494 s inside the 1,500 s wall ceiling (`shard_wall`), which
`main` crossed in all three.

- **The app start.** The median process of a small target that still has an app of
  its own takes 0.9 s, from 1.8 s. The fixture opens its connections when a test
  asks for one, where it opened 25 first, and the dev profile optimizes the few
  dependencies a start and a query spend their time in
  ([docs/testing-ci.md](../testing-ci.md), "Dependencies optimized").
- **Groups.** 105 small targets share eight apps
  (`.config/ci-test-groups.txt`): 53 s over both passes, from 421 s.
- **Migrated templates.** A test that needs a database of its own copies one that
  holds every migration, or every migration up to the one it is about
  (`migrated_db`). About fifty files applied them all again, often in each test.
- **The expensive targets.** [docs/testing-ci.md](../testing-ci.md), "Writing a
  test that costs little", lists what each spent its time on.

A change that makes every target faster does not show in the normalized total by
itself: a shard divides its times by how fast its runner looks against
`.config/ci-test-weights.txt`, so the runner looks faster instead. The weights
were measured again with this change for that reason.

## Failures that depend on how the suite is run

Not caused by this change; seen only in the runs named, and recorded because the
full command is meant to be green and on this pod it is not:

- **Concurrent lanes: pool timeouts.** Across five lane runs, `edge_cache_test`
  (twice), `client_ip_storage_test`, `import_job_test`, `rate_limit_roles_test`
  and a dozen binaries in the 4 lane run failed with `pool timed out while
  waiting for an open connection` or a timing window (`timer_test`). They pass
  on their own and in the serial run. The lanes share one PostgreSQL, whose
  stalls under `field_index_test`'s database copies and 3 or 4 busy lanes
  starve a pool; setting each lane's `DATABASE_MAX_CONNECTIONS` to 6 (3 lanes)
  may add to it, but 2 lanes with the fixture's own pool sizes failed too.
  Nothing here fixes it; a lane count or thread count that this pod bears
  without flakes would need its own measurement.
- **One database: `integration_test::e2e_admin_list_users`.** With
  `--lanes 1` on the long lived `trovato_test`, the first page of
  `/admin/people` no longer holds the test's user, because earlier runs left
  users that sort before it; the lane databases are as old but are not as full.
  This is the "local gate is stronger than CI" interference `CONTRIBUTING.md`
  names, not a regression of this change.

The "passes twice in a row" check therefore cannot be met on this pod: both 3 lane passes
ended red on `field_index_test` plus a different pair of flakes each.

## Pre-existing failures

Reproduced here on a clean tree in the baseline runs, before any cut:

- `field_index_test::a_gather_request_sends_an_exact_number_of_statements`:
  expects 5 statements, sees 6 (an extra `url_alias` lookup). Also the
  slowest target by far.
- `plugin_mail_test::with_no_smtp_configured_the_plugin_is_told_so` (404, fails
  in the serial runs; passed in the lane runs). The earlier session found the
  same, and also `user_directory_test`, which did not fail here.

`scripts/ci-scripts-test.sh` has one check, `smtp: openssl computes the same
password`, that fails on this pod because it has no `xxd`; the rest pass.

## Slowest tests

From one 3 lane run (times under contention):

| Test | Seconds |
|---|---|
| `field_index_test::a_save_during_the_fill_keeps_its_value` | 300 |
| `field_index_test::a_gather_request_sends_an_exact_number_of_statements` | 232 |
| `field_index_test::a_number_too_large_for_numeric_reads_as_none` | 229 |
| `field_index_test::a_save_keeps_the_copy_current` | 226 |
| `field_index_test::an_unmarked_field_stays_whole_until_its_drop` | 168 |
| `field_index_test::an_unmarked_field_has_no_index_and_still_answers` | 141 |
| `incremental::random_updates_decode_equal_to_a_full_build` | 139 |
| `field_index_test::an_expired_content_type_entry_still_reads_by_kind` | 139 |
| `field_index_test::the_setting_creates_and_drops_the_index` | 138 |
| `field_index_test::drains_at_once_build_every_index` | 112 |

## `scripts/test-changed.sh`

Selection logic is covered by `scripts/ci-scripts-test.sh` (a made up
workspace and a fake `cargo`, no build, no database). Selection on a one line
change to `crates/kernel/src/services/redirect.rs`, run on this tree with
`cargo test` stubbed out:

```
Selected:
  unit tests (--lib --bins): trovato-kernel
  integration target feed_test, redirect_account_routes_test,
  redirect_plugin_toggle_test, redirect_query_match_test, redirect_query_test,
  redirect_under_user_test, redirect_writes_test, tenant_isolation_test
Inner loop only: run scripts/test-all.sh before you finish.
```

The real run of that selection took 20 min 4 s in the earlier session on a pod
of the same size, almost all of it `trovato-kernel` recompiling and the selected
binaries relinking; the tests themselves took seconds. This session did not
repeat it, because it would have invalidated the build every other measurement
here ran on.

## Limits of this record

- **Three lanes is not yet stable here.** Of the three lane runs on this pod's
  weights, one failed `import_job_test` and the next `rate_limit_roles_test` and
  `edge_cache_test` (pool timeouts), where the serial baseline did not. The
  default stays 3 as the fastest count tried, but two consecutive clean default
  runs are not on record; `--lanes 1` is the run to trust after touching shared
  fixtures, and `--lanes 2` or `--threads 3` the first thing to try when a lane
  flakes. The runner now shrinks the pools it hands out (and refuses a layout
  that cannot fit) so the pool part of that is bounded by the server's limit.
- **No cold run after the change, and no top twenty lists.** The cold build
  was measured once before the change (it took a restart); no matching cold
  run followed it, and the binary and test tables hold the ten slowest of the
  runs made, not twenty.
- **No folding trial.** Building and linking is over the 30 percent bar, so
  folding a first area was the next step, and it was not tried. The reason
  recorded above (337 files, a race to fix per area) is a reason to pick one
  small area first, not to skip the trial; it is the next thing to do.
- **Test names.** The only test file this branch changes is
  `crates/kernel/tests/config_storage_test.rs`, where the same test
  functions keep their names (checked against `origin/main` by function name); the whole suite inventory comparison is the
  command under "How to reproduce" and was not rerun for every binary.

## How to reproduce

```sh
# machine
nproc; free -g; df -h .; rustc -vV
psql "$DATABASE_URL" -tAc 'SHOW max_connections'; which redis-cli

./scripts/ci-build-plugins.sh

# cold
cargo clean && ./scripts/ci-build-plugins.sh
time cargo test --all --no-run --timings
time env RUST_TEST_THREADS=3 cargo test --all --no-fail-fast
du -sh target

# warm, before
touch crates/kernel/src/lib.rs
time env RUST_TEST_THREADS=3 cargo test --all --no-fail-fast
# the rebuild alone
touch crates/kernel/src/lib.rs && time cargo test --workspace --no-run

# warm, after
touch crates/kernel/src/lib.rs
time ./scripts/test-all.sh --lanes 3        # also 2 and 4; --lanes 1 is the single database run

# per binary and per test times of CI's own path
SHARD=1 TOTAL_SHARDS=1 TIMINGS_FILE=target/targets.txt TEST_TIMINGS_FILE=target/tests.txt ./scripts/ci-test-shard.sh

# the test inventories, before and after (every test name, doctests included);
# run on main and on the branch and diff the files, the diff must be empty
cargo test --all -- --list --format terse 2>/dev/null | sort > target/tests-$LABEL.txt
cargo test --all --doc -- --list 2>/dev/null | sort >> target/tests-$LABEL.txt
diff target/tests-main.txt target/tests-branch.txt
```
