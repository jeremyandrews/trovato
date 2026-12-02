# Testing in CI

How the CI workflow (`.github/workflows/ci.yml`) runs the tests, where a new
test lands, and the time budget that keeps a pull request's wait short.

## How CI is split

Every job starts at once, so the slowest job is how long a pull request waits.
The test work is in four jobs.

**Unit and doc tests** (`unit`), one runner with its own Postgres and Redis
(some unit tests use them) and the WASM plugins (some load them). It runs, in
order, each step whatever the one before it did:

1. the migration compatibility rule, on its own so a failure says what it is;
2. every library unit test (`--lib`), under nextest;
3. every binary target's unit tests (`--bins`), under nextest;
4. every doc test (`--doc`), under cargo;
5. the slow test budget (below), over both JUnit reports and the doc timings.

Until B422 these ran one part on each of Test shards 1 to 3, before that
shard's integration tests, and so set the slowest shard's time. The job
restores the Test job's dependency cache and saves none of its own.

**Test**, four shards. Each shard is one runner with its own Postgres and
Redis. Every shard runs:

1. Its share of the integration test targets (`scripts/ci-test-shard.sh`),
   twice, against the same database, then the guards that the second pass did
   not grow the shared fixture and that the shared conference fixture is unique.

2. The slow test budget (below), over both passes.

**Cluster** builds the release image and runs `cluster_test` against two
kernels behind a proxy, under nextest.

**Coverage**, four shards, on every pull request as on every push to `main`.
The number it reports gates nothing, but the job runs every test again under
instrumentation and can fail like any other. It ran only after a merge until
B371, and so failed on every push to `main` for two days while every pull
request showed green. Shard 1 runs the library unit tests and shard 2 the
binary targets' (no doc tests; this is how the Test shards split them before
B422), and each runs the same integration targets as the Test shard of its
number,
through `scripts/ci-test-shard.sh` with `CARGO_TEST="cargo llvm-cov
--no-report"`, once: `SHARD=1 TOTAL_SHARDS=4 ./scripts/ci-coverage-shard.sh`
is the whole step. Both parts always run, so a failing unit test does not
hide the integration targets. Sharded for disk as much as for time: one
runner holding every instrumented test binary ran out of space.

In the Unit and doc tests job, a failing migration rule or unit step does not
skip the steps after it: each runs on the outcome of the plugin build, not on
the default `success()`. In the Test job, every step from the disk wait on
runs on the outcome of the step before it in the integration chain.

### Unit tests under nextest, integration targets under libtest

Unit tests build nothing on start, so nextest's one process per test costs
nothing and buys isolation: no test sees another's environment variables or
globals, and they all run at once.

The integration targets are different. Every process builds its own `TestApp`:
the WASM plugins compiled, the templates parsed, the database checked. Measured
on `front_page_test`, its fifteen tests take 3.6 s in one process and 26 s as
fifteen processes, 45 CPU-seconds against 3.3. A four core runner cannot win
back thirteen times the work, so these targets run under libtest: one target at
a time, its tests in parallel inside it. That is also what the targets' own
locks (the `static` mutexes at the top of many files) are written for, and what
a local `cargo test` does.

The integration targets of one shard build and run in a single `cargo test`
invocation, so a target in another package (`trovato-mcp`) does not rebuild the
kernel under different features.

### The shared fixture is a library

Every integration target is its own test binary, and every binary compiles
what it includes. The shared fixture (`TestApp`, `shared_app`, `run_test` and
the rest) is the crate `trovato-kernel-test-common`, in
`crates/kernel-test-common`, so it is compiled once per shard;
`crates/kernel/tests/common/mod.rs` re-exports it, and a test file still says
`mod common;`. Until B396 it was that module's own source, compiled again into
each of some 250 binaries: 3.6 of a binary's 4.4 seconds to build, and with
four build jobs, building every kernel test binary took 336 s against 111 s
now (measured locally, 2026-12-01). Put new shared helpers in the crate, not
in a file beside `mod.rs`; a file there is compiled into every binary that
includes it.

The price is on the library unit tests. The crate is a dev-dependency of
the kernel and depends on the kernel library, and cargo builds every
dev-dependency before a package's unit tests, so the kernel's `--lib` unit
test build waits for the kernel library instead of building beside it. On
shard 1 that step went from about 185 s to about 280 s, which is why B422
moved the unit and doc tests out of the shards into their own job.

### Four tests at a time inside a target

`scripts/ci-test-shard.sh` sets `RUST_TEST_THREADS=4`, the runner's core
count. Every `TestApp` opens a pool of up to 25 connections against a Postgres
allowing 100, and with more threads the busiest targets (`config_storage_test`)
time out waiting for one. Set the variable to run more or fewer.

Tests that share site-wide state take a `static` lock, and two things about
parallel tests have to be right for that lock to work:

- **Hold the lock through cleanup.** `common::run_test` runs the cleanups a
  test registered with `defer_cleanup` after the test body returns, so a guard
  bound with `let _guard = LOCK.lock().await;` is released before the restore
  runs, and the next test sees the unrestored state. Pass the guard to
  `common::hold_until_cleanup(LOCK.lock().await)` instead: it is dropped after
  the last cleanup. (A lock taken by a helper that a test calls more than once
  keeps `let _guard`; it is released before the helper is called again.)
- **Invalidate the caches your raw writes skip.** A model-level write (a menu
  link, a tile) does not bump the process's caches the way the admin routes
  do, and a concurrent test's request refills the cache in between. Invalidate
  it (`menu::navigation::invalidate_config_menus()`), or wait for the
  generations with `common::settle_cache_generations()`.
- **A restore must outlast the bumps it follows.** A save through an admin
  route bumps a cache kind, and every server acts on the bump at its next
  poll; for the themes cache that means reloading the active theme from the
  database. A cleanup that deletes the stored setting and releases the lock at
  once lets that reload arrive in the next test's turn, over whatever it has
  just set. End such a cleanup with `common::settle_cache_generations().await`
  (`restore_stock_on_exit` in `appearance_test`).
- **An invalidation is not enough for a cache read back at once.** A render
  that began reading the menus before your write can fill the cache after
  your invalidation, without your link, for the cache's whole TTL. A test
  that writes a menu link and then reads it off a page holds a lock that the
  other renders in its file respect (`MENUS` in `nav_landmarks_test`,
  `gather_permission_test` and `language_navigation_test`, `MENU_CACHE` in
  `menu_tree_test`).

A test that captures one request's events with `.with_subscriber(..)` must call
`common::scoped_subscribers_see_every_callsite()` first. Without it a
concurrent test's request can fix a callsite's interest at "never", and the
capture misses those events for the rest of the binary (see the function's
comment).

A table a plugin creates on first use, from more than one test, is created
under a Postgres advisory lock: `CREATE TABLE IF NOT EXISTS` is not safe
against itself.

### Dependencies optimized

`Cargo.toml` builds argon2 and Cranelift (and what they need) at
`opt-level = 3` in the dev profile. Most of a test's CPU is in those two, and
this cuts it about three times. Optimizing every dependency cuts it further but
triples a cold dependency build in CI; the comment there has the numbers. The
workspace's own crates still build unoptimized.

The Test job also builds with line tables instead of full debug info
(`CARGO_PROFILE_DEV_DEBUG`): backtraces keep their files and lines, and the
build takes a quarter less CPU. A local build is unchanged.

## Where a new test goes

Nowhere in particular: there is no list to add it to.

- A unit test (`#[test]` in `src/`) or a doc test runs in the Unit and doc
  tests job.
- A new file in `crates/*/tests/` is found by `cargo metadata` and given to one
  shard. Until its time is recorded in `.config/ci-test-weights.txt` it is
  scheduled at the `@default` weight.

An integration target must pass alone on a fresh database: the shard it lands
in, and which targets share its database, change whenever the weights do. If it
needs a plugin's tables, call `common::ensure_plugin_tables`; if it needs a
plugin enabled, enable it; never rely on a target that sorts before it.

## The budgets

| What | Budget | Where |
| --- | --- | --- |
| One test | 30 s, else on the allowlist with its time and reason | `scripts/ci-slow-tests.sh`, `.config/slow-tests.txt` |
| An allowlisted test | twice its recorded time | the same |
| A Test shard | 30 minutes: expected 20, plus half (measured 2026-12-02, below) | `timeout-minutes` on the Test job |
| Unit and doc tests | 13 minutes: expected 8.6, plus half (7.7, 8.6 and 7.1 in run 46837944018, 2026-12-02) | `timeout-minutes` on the `unit` job |
| A Coverage shard | 40 minutes: expected 26, plus half | `timeout-minutes` on the Coverage job |
| Cluster | 40 minutes: expected 27 (a pull request that changes `Cargo.lock`: 24 and 30 in two runs), plus half | `timeout-minutes` on the Cluster job |

nextest marks a unit test SLOW in the log after 10 s (`slow-timeout` in the
`ci` profile, `.config/nextest.toml`). That is a warning; the 30 s line is the
gate, and it applies to each test:

- unit tests, from nextest's JUnit report;
- integration tests, from libtest's `--report-time`, which a stable toolchain
  accepts when the test process sees `RUSTC_BOOTSTRAP`. `scripts/ci-test-shard.sh`
  sets it through a runner, for the test process only: build scripts read it to
  switch on nightly-only code, so setting it for the build would change what is
  built;
- doc tests, one crate at a time (`doc::<crate>`), because rustdoc rejects
  `--report-time` on a stable toolchain.

libtest times a test from its start, so a test that waits for a lock is charged
the wait. That is why the allowlist takes a whole target as well as a test: a
target entry covers each of its tests, and is for a target whose tests queue on
one lock by design (`plugin_queue_v2_test`), where the last test in the queue
carries nearly the whole target's time.

An allowlist line is `name | measured seconds | reason`. The name is what the
guard prints: `<binary id> <test name>` for a unit test, `<package>::<target>
<test name>` for an integration test, `doc::<crate>` for doc tests, or a bare
`<package>::<target>` for a target as above.

The budget step of each shard, and of the Unit and doc tests job, passes
every report that job should have, and fails on one that is missing or empty.
Both unit steps write nextest's JUnit report to the same path, so
`scripts/ci-unit-tests.sh` deletes it before each and keeps each step's
under a name of its own (`target/ci-timings/unit-lib.xml`, `unit-bins.xml`);
a step that wrote none leaves its copy missing, and the budget fails on it. `scripts/ci-scripts-test.sh` tests the parser
(`scripts/ci-test-timings.awk`), the guard and the shard script's target
checks against made-up output; it runs first on shard 1 and in
`scripts/pre-commit-check.sh`.

### Where a Test shard's minutes go

Measured 2026-12-01 and 2026-12-02 from the job step times and the
`test-timings-shard-N` artifacts, in seconds. *Setup* is the runner, the
containers, the toolchain, the cache restore, the WASM plugins, Node,
Pagefind and MinIO. *Unit* is the shard's unit or doc step and its wait for
disk space (since B422, the wait alone). *Build* is the first integration
pass less its tests' own time: compiling and linking the shard's test
binaries, and the kernel library too where no unit step built it first.

| Run | Shard | Setup | Unit | Build | Pass 1 tests | Pass 2 | Wall |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 45438628822, three shards, when the budget was set | 1 | 84 | 123 | 353 | 176 | 174 | 15.3 min |
| | 2 | 77 | 181 | 441 | 136 | 134 | 16.2 min |
| | 3 | 87 | 96 | 533 | 251 | 233 | 20.1 min |
| 46720291922, before | 1 | 104 | 175 | 423 | 237 | 225 | 19.5 min |
| | 2 | 78 | 427 (cold cache) | 415 | 183 | 178 | 21.5 min |
| | 3 | 101 | 203 | 584 | 279 | 272 | 24.1 min |
| | 4 | 105 | 116 | 631 | 392 | 369 | 27.0 min |
| 46754833195, after | 1 | 94 | 287 | 258 | 293 | 294 | 20.5 min |
| | 2 | 107 | 299 | 294 | 257 | 237 | 20.0 min |
| | 3 | 101 | 137 | 258 | 295 | 281 | 18.0 min |
| | 4 | 106 | 48 | 425 | 263 | 253 | 18.4 min |
| 46798116419 attempt 3, before B422 | 1 | 98 | 228 | 212 | 181 | 173 | 15.0 min |
| | 2 | 105 | 244 | 179 | 200 | 193 | 15.5 min |
| | 3 | 109 | 188 | 298 | 313 | 295 | 20.1 min |
| | 4 | 86 | 39 | 373 | 203 | 197 | 15.1 min |
| 46837944018 attempt 3, after B422 | 1 | 88 | 82 | 290 | 210 | 199 | 14.6 min |
| | 2 | 92 | 26 | 376 | 287 | 278 | 17.8 min |
| | 3 | 101 | 25 | 522 | 299 | 296 | 20.9 min |
| | 4 | 88 | 30 | 476 | 322 | 319 | 20.6 min |

Run 46748047179, the same change before the `--workspace` fix below, took
18.3, 20.7, 15.0 and 14.2 minutes. Against 45438628822, the pass 1 and 2
test time per shard roughly doubled (104 new targets, about 470 s a pass in
all), and the build grew with the number of binaries until the fixture
stopped being compiled into each.

B396 found three causes for the growth from 20 minutes to 27. Building was
the largest: each new test file paid about six seconds of compiling
`tests/common` again, and some 100 were added in a week (see "The shared
fixture is a library"). Shards 1 and 2 compiled the kernel library twice,
because their unit step selected the whole workspace and the integration step
selected packages with `-p`, which resolves other features (trovato-mcp turns
on clap's `env`); `scripts/ci-test-shard.sh` now passes `--workspace`. And
`@shard4` was 0 though shard 4 builds the kernel library and waits for the
disk before its first test, so it was planned three minutes of tests too
many. `field_index_test`, the slowest target, now copies one seeded template
database per test instead of seeding twelve, which took it from 146 to 174 s
to 71 s over both passes.

Runner speed alone moves a shard by two minutes or so: run 46754833195's
tests took a fifth longer than 46748047179's on the same commit's partition.
A shard that restores no cache (8 of 25 shard starts in the runs above, most
of them before B371 stopped pull requests saving caches) spends another four
to six minutes building dependencies.

B422 moved the unit and doc tests into their own job, and it did not make
the slowest shard faster. Over three attempts each, the slowest warm shard
took 21.7, 19.4 and 20.1 minutes before (run 46798116419) and 20.0, 20.0 and
20.8 after (run 46837944018), with the new job at 7.1 to 8.6. The unit and
doc work left the shards, but two costs came back on every shard: each
builds the kernel library itself at the start of its first pass (79 to 180
s), which shards 1 to 3 used to get from their unit step, and each waits for
the disk space on its critical path (22 to 85 s), where the unit step used to
hide the wait. Runner speed, which moved the same partition from 14.6 to 20.9
minutes, outweighs what is left.

## Remeasuring

Each shard uploads its timings as the `test-timings-shard-N` artifact: one
line per integration target per pass (`pass-N.txt`) and one per integration
test (`pass-N.tests`). The Unit and doc tests job uploads `test-timings-unit`:
the two JUnit reports and the doc tests' timings (`doc.txt`). To rebalance,
take a recent run's artifacts and set each target's weight to the sum of its
two passes. Set the `@shard` lines to what each shard does before its first
integration test: its wait for the disk space plus the kernel library and
fixture build at the start of its first pass (the log's `Compiling
trovato-kernel` to its first test binary). Set `@per_target` to what building
one test binary costs: pass 1's step time minus its targets' own times, less
that library build, over the number of targets. Count each fixed cost once, in `@shard` or in
`@per_target`, never both. The
partition is longest first onto the least loaded shard, so the weights only
need to be right relative to each other.

The timeouts are budgets for a hang, not for a slow run: if the expected times
move, move them too, to the new expected time plus half, and say so in their
comments. A cold dependency cache (a new toolchain, a change to the dev
profile) adds about six minutes to a Test shard. Caches are saved on `main`
only: the repository has 10 GB of cache storage, and when pull requests saved
their own copies they pushed `main`'s out, so `main`'s next run started cold.
Keep `main`'s caches together under 10 GB (the Actions caches page, or
`gh api repos/{owner}/{repo}/actions/cache/usage`); a job that adds one should
say what it costs.

Locally, with Postgres and Redis up (`docker compose up -d postgres redis`):

```sh
createdb trovato_test   # once; the harness migrates it
export DATABASE_URL=postgres://trovato:trovato@localhost:5432/trovato_test
export REDIS_URL=redis://127.0.0.1:6379

# one shard, as CI runs it, with its timings
time SHARD=1 TOTAL_SHARDS=4 TIMINGS_FILE=/tmp/shard1.txt ./scripts/ci-test-shard.sh
./scripts/ci-slow-tests.sh /tmp/shard1.txt

# the unit tests, with the JUnit report the guard reads
cargo nextest run --workspace --lib --bins --profile ci
./scripts/ci-slow-tests.sh target/nextest/ci/junit.xml

# every test that exists, by name: nothing may disappear from these
cargo nextest list --workspace --run-ignored all --message-format oneline
cargo test --all --doc -- --list
```
