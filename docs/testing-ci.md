# Testing in CI

How the CI workflow (`.github/workflows/ci.yml`) runs the tests, where a new
test lands, and the time budget that keeps a pull request's wait short.

## How CI is split

Every job but one starts at once, so the slowest of them, plus the few
seconds of the one after the Test shards (*Test time budgets*, below), is how
long a pull request waits. The tests are compiled once and run in five jobs,
and a sixth holds them to their time budgets (B219, "Compile once" below):

**Build tests** builds the WASM plugins (`scripts/ci-build-plugins.sh`) and
every integration test target once, in one cargo invocation
(`PREBUILD=<manifest> BUNDLE_PARTS=4 ./scripts/ci-test-shard.sh`): the
kernel's ~400 targets as one bundle a core, four at most, the targets of the
other packages as their own binaries, and the binary the tests start
(`trovato`). It packs them, the manifest that names them and the plugins
into one artifact, `prebuilt-tests`.

**Test**, six shards (four until B619a). Each shard is one runner with its
own Postgres and Redis, which builds nothing. It starts with every other
job, sets up (Node, the Pagefind CLI, MinIO), waits for the `prebuilt-tests`
artifact and unpacks it, then:

1. Runs its share of the integration test targets
   (`PREBUILT=<manifest> ./scripts/ci-test-shard.sh`) twice, against the same
   database, then the guards that the second pass did not grow the shared
   fixture and that the shared conference fixture is unique. A pull request
   that touches neither the shared fixture nor the CI runs its share once
   ([One pass](#one-pass)).
2. The slow test budget, then the target and shard time budgets (below, and
   "Keeping tests short").

**Unit tests**: the migration compatibility rule, then every library unit
test (`--lib`) and every binary target's unit tests (`--bins`), under
nextest, and the slow test budget over their JUnit reports.

**Doc tests**: every doc test (`cargo test --all --doc`), and the slow test
budget over their times.

**Scripts under macOS bash 3.2**, one small job on a macOS runner:
`scripts/ci-check-bash32.sh` requires every tracked shell script to parse
under the stock `/bin/bash` (3.2) and to use no construct newer than 3.2,
and the timing scripts' tests run with `/bin/bash` first on `PATH`
(`scripts/ci-bash32-tests.sh`, which also runs on a developer's Mac). Every
other job runs bash 5 on Linux, where such a construct passes unseen and
then breaks the local gate on every Mac (B575h). Write scripts for 3.2: no
`mapfile`, no associative arrays, no `${var,,}`, and a case statement inside
a `$( )` gives each pattern its leading `(`, as in `("$ROOT"/*)`. The check
lists every construct it refuses; a line that only names one, in a string,
ends in `# bash32: ok`.

`scripts/ci-scripts-test.sh` runs its cases in groups, on every system, five at a
time and each in a directory of its own (`scripts/case-groups.sh`, B575bc and
B575ca). A group's output is printed whole once it has ended, whichever ends first,
so a failed case is shown even while another group hangs. A group that stops before
its last case fails the run, and a run cut short ends every process its groups
started. A new case goes in the function of its group and reads only what that
group wrote; a new group is a function `<name>_cases` and its name in the loop at
the end of the script. No group may be so long that the others wait for it alone:
split one that is.

On macOS the other four test scripts run beside that one, and the step ends with
the seconds each group took. If the tests are not done after 200 s, the job prints
a warning then, while they go on, that names the three slowest groups, with those
still running by their time so far, and before one that ended after as many seconds.
It fails nothing. Nothing is printed if installing the toolchain, which comes first
and alone, is what hangs. Find what was added to those groups before raising the
limit. Most of what these cases take is
starting processes, so a case that starts a hundred is what to look for.

**Test time budgets**, one small job after the Test shards: the weights
drift and suite gates, which need every shard's timings, and a job summary
of each shard and the suite against their budgets. The drift only warns.

**Cluster** runs `cluster_test` against two
kernels behind a proxy, under nextest. Then it runs the hosting's restore
drill with the same image (`deploy/aws/scripts/test-restore-drill.sh`): a site
with files is dumped, changed, restored to the moment of the dump into a second
database and bucket, and checked. It compiles nothing. The image is the release
image, built by the **Cluster image** job, on `main`, on a dispatched run and on
a pull request that changes what the image build reads specially; on any other
pull request it is assembled from what the run built anyway
([below](#the-cluster-jobs-image)).

**Coverage**, six shards like the Test job, on every push to `main` that
gets a run, and on a pull request that changes something that can break the
job itself ([below](#what-a-pull-request-may-skip)). The number it reports
gates nothing, but the job runs every test again under instrumentation and can
fail like any other. It ran only after a merge until B371, and so failed on
every push to `main` for two days while every pull request showed green; from
then until B575bv it ran on every pull request. Shard 1 runs the library unit tests and shard 2 the
binary targets' (no doc tests), and every shard its share of the integration
targets over six shards, through `scripts/ci-test-shard.sh`, once,
building its own binaries. Shard 1's share is smaller than the others', to
make room for the unit tests (see [Coverage's split](#coverages-split)): `SHARD=1 TOTAL_SHARDS=6
./scripts/ci-coverage-shard.sh` is the whole step. It builds under the
environment `cargo llvm-cov show-env` sets, so plain `cargo test` and
`cargo nextest run` build instrumented binaries, and the shard's kernel
targets build as one bundle, as in the Test job (below); `cargo llvm-cov
report` then reads every test process's profile. Both parts always run, so
a failing unit test does not hide the integration targets. Sharded for disk
as much as for time: one runner holding every instrumented test binary ran
out of space.

The step runs under `scripts/ci-watchdog.sh` (B575f), which logs each
target's start and end with the time, a heartbeat each minute with the
runner's memory, swap, load, disk and pressure stalls, and the least memory
the step saw. Seven minutes before the job's limit it dumps what still runs
(the processes, the tests libtest reports as running over 60 s, the last
lines of output); three and a half minutes before, it dumps again and stops
the step, which fails naming the target that ran. A shard cut by the limit
itself had lost its whole log: the runner never uploaded it.

In the Unit tests job, a failing migration rule does not skip the unit
tests, nor a failing library unit test the binaries': each runs on the
outcome of the plugin build. In the Test job, from the unpacking on, each
step runs on the outcome of the one before it in its chain, not on the
default `success()`, so the budget steps still run after a failing guard.

### What a new push cancels

When a push to a pull request starts a CI run, that run cancels the pull
request's older one, by the `concurrency` block of `ci.yml` (B575ar); a push
the path filters skip starts none and cancels none.

Pushes to `main` share one group (B575bv). The run that is going always
finishes, the newest commit's run waits for it, and a run that was already
waiting is dropped, which GitHub shows as *cancelled* with no jobs. So `main`
never has more than one CI run going and one waiting, and some commits on it
never get a full run of their own: the next run tests them together with what
came after. Before, every merge added a full run of about 550 job minutes to
the queue. The nightly run and runs started by hand have a group each: they are
never cancelled by another run and never wait for one.

A dropped run is not a failure. To give its commit one anyway, dispatch CI on
it; `--ref` takes a branch or a tag, so a commit that is no longer the head of
`main` needs a branch for the moment:

```sh
git push origin <commit>:refs/heads/ci-<commit>
gh workflow run ci.yml --ref ci-<commit> -f runs=0
git push origin --delete ci-<commit>             # once the run has ended
```

What reads the CI run of a commit on `main`, and what each does with a dropped
one:

| Reader | A dropped run |
|---|---|
| The Flake gate dispatched on `main` (`scripts/ci-wait-prebuilt.sh`) | Takes a run dispatched on the same commit if there is one; otherwise ends at once, saying that the run was dropped, that no test failed and how to start one. |
| The Flake gate's daily run | The same wait, and then it builds the tests itself, as for a commit with no run. |
| `refresh-weights.yml` | Reads the last eight successful push runs, so it passes over a dropped one and reaches further back. |
| `docker-publish.yml` | Reads no CI run. It cancels its own older run for a branch, as before. |
| A release | Needs a finished, green CI run on the exact commit to be tagged; dispatch one if it was dropped ([RELEASING.md](RELEASING.md#3-the-gates)). |

### What a pull request may skip

Four pieces of work take more than half of a full run's job minutes: Theme
accessibility (143 of 552 in run 52307350749), Coverage (111) and the second
pass of the Test shards (about 45), and the release image the Cluster job
tests ([below](#the-cluster-jobs-image)). A pull request runs each only as far as its
change can affect it (B575bv, B575bx). The fifth answer is whether the
administration is checked (B575cd) and in which modes (B575ce), and the sixth
whether the [Pagefind Harness](#the-pagefind-harness-and-the-release-build) runs (B575cf). The job *Which checks this change needs*
(`changes` in `ci.yml`) decides, from the files the pull request's merge commit
changes, by the rule in `crates/ci-tools/src/changed_jobs.rs`, and its summary
gives the reasons. A list of files that cannot be read, is empty, or holds fewer
files than the pull request says it changes runs everything. When that job fails,
Coverage, every theme and the Pagefind Harness run, the release image is built and
the administration is checked in every mode; the Test shards do not read it, and each asks the
same rule itself ([One pass](#one-pass)). The job runs on pull requests alone: a push to `main` and a
dispatched run always run everything, and the nightly run always runs the theme
checks on every theme and the administration's in every mode (it has never run
Coverage). Every other job runs on every pull request as before, the kernel of
the accessibility checks included, but one: `Build` never runs on a pull request.

What a pull request leaves out can therefore fail on `main` first. That is
accepted: it is a break in a theme or in a mode of the administration the pull
request did not check, a break in the administration from a path wrongly on the
list that skips its checks, a test that passes once and fails on a used database, what
only instrumentation brings out, what only the optimised release build does, and a
kernel change that breaks the Pagefind Harness.

**Coverage** runs when a changed path is one of these: `.github/`, `scripts/`
(the list of plugins the job builds is there), `.config/`, `.cargo/`,
`crates/ci-tools/`, `docker/postgres/init/` (what `scripts/ci-database-role.sh`
applies), `rust-toolchain.toml`, or any `Cargo.toml`, `Cargo.lock` or
`build.rs`. Its tests are the ones the Test shards and Unit tests run, so what a
pull request can no longer show is a failure that only instrumentation brings
out: a disk that fills, a test too slow under it, a shard over its limit. Such
a failure shows on `main`.

**Theme accessibility** answers with none, a list of themes, or all:

- *None*, when every changed path is on the list below.
- *All*, when a path the theme jobs themselves run on changes:
  `tests/theme-a11y/`, `.github/workflows/ci.yml`, a script those jobs run
  (`scripts/ci-database-role.sh` with `docker/postgres/init/`, which it applies,
  and `scripts/ci-theme-a11y-*.sh`) or the rule itself. A unit test holds the
  scripts to what `ci.yml` names.
- *A list* for everything else: the two standing themes, every theme whose own
  directory `themes/<name>/` changed, and every theme built on one of those
  (`base` in its `theme.toml`).

The two **standing themes** are `trovato_rs` and `pietra` (`STANDING_THEMES` in
the rule). They were chosen on 2026-12-29 from the 600 newest CI runs, from
2026-12-24 on, in which 12 pull request runs failed a theme:

- `trovato_rs` failed in 11 of the 12 and alone in 10. In nine of those ten the
  stylesheets went over the size budget, which this theme, on top of Manuale's
  styles, reaches first. The twelfth run failed all six themes that finished
  (this one and Manuale were cancelled), so any would have shown it. Without
  `trovato_rs`, ten of the twelve would have reached `main`. Its demo site is the project's
  (`progetto`): a front page of its own, documentation with its menu, contents
  and pager tiles, code, and two languages. It runs the most tests of any theme
  (1,699, against 910 to 1,503).
- No other theme stood out by failures, so the second was chosen for what
  `progetto` lacks: photographs and comments. `pietra`'s site (`family`) has 19
  posts with a photograph and the deep comment thread, and the theme brings its
  own comment template, web fonts with serifs, a photograph header and the tests
  of a conversation. `cronaca`'s site (`kernel`) has the most comments, but no
  photograph, and its code blocks are checked on every theme.

They must exist and have different demo sites, which a unit test checks. The
pair takes about 45 job minutes, all eight about 145.

This is the list that skips the checks whole:

| Path | Why it cannot change a theme's demo site or its checks |
|---|---|
| `crates/*/tests/` | Integration tests and their fixtures. None is among the files Cargo lists as inputs of the `trovato` binary (`target/debug/trovato.d`); the sources that include a fixture do so in unit tests. |
| `crates/kernel-test-common/src/` | A development dependency only: not in `cargo tree -p trovato-kernel -e normal,build`, and not among the binary's inputs. |
| `plugins/*/src/` | A plugin's Rust code is used only once compiled to WebAssembly. The theme jobs build and unpack no plugin and no compiled one is committed, and the kernel links none. The rest of a plugin's directory is not on the list: the kernel reads every manifest it finds on disk, and the templates, stylesheets and migrations of those enabled by default. A unit test fails if the job, a script it runs or a spec names a plugin or a compiled module outside a comment, or if the kernel's artifact holds more than the kernel. |
| `verification/`, `deploy/`, `docs/`, `changelog.d/`, `upgrading.d/` | Not among the binary's inputs, and neither the kernel, `tests/theme-a11y/` nor the demo content (`assets/demo/`) reads them. |
| `*.md` at the root of the repository | The same. A crate's README is not on the list: two are compiled in. |
| `.cargo/advisory-db-pin` | Read by the security audit's scripts alone. |

To add a path, bring evidence of the same kind: that it is not in
`target/debug/trovato.d`, and that nothing a theme job runs reads it. To see
what the rule says of a list of files, one a line:

```sh
cargo run -q -p trovato-ci-tools --bin ci-changed-jobs -- --list files.txt
```

`theme-a11y-themes` takes the answer (`scripts/ci-theme-a11y-themes.sh`); one it
cannot read, or that names a theme that does not exist, is every theme. The job
`Theme accessibility` names in its summary the themes checked and those left to
`main`, or says that the checks were skipped (`scripts/ci-theme-a11y-result.sh`).
It works the list out again itself, and fails when a part failed, was cancelled,
was skipped for any other reason, or did not run on the themes it should have.

**Admin accessibility** opens every page of the administration, or none. What is
decided is in which of its four modes (`light`, `dark`, `narrow`, `rtl`;
[accessibility.md](admin/accessibility.md#in-ci)):

- *None*, when every changed path is on the list below, which is the themes' list
  without `plugins/*/src/` and `docs/admin/`.
- *All four*, when not every path is on that list and a changed one is a
  stylesheet anywhere (`.css`, `.scss`, `.sass`, `.less`) or one these checks
  run on: `tests/admin-a11y/`, `parts.mjs`, `costs.json` and `unpack-kernel.sh`
  in `tests/theme-a11y/scripts/` (the dealing of the parts and what unpacks the
  kernel), `.github/workflows/ci.yml`, `scripts/ci-admin-a11y-*.sh`,
  `scripts/ci-database-role.sh` with `docker/postgres/init/`, or the rule
  itself. A unit test holds the scripts to what `ci.yml` names.
- *`light` and `rtl`* (`STANDING_MODES` in the rule) for everything else, in two
  parts as for all four, each about half as long. In one part they took 14 to 22
  minutes and were often the last job a pull request waited for.

This is the list that skips the checks whole (`cannot_change_the_administration`
in the rule). What it shares with the themes' list is written once there
(`cannot_change_a_site`):

| Path | Why it cannot change the administration or its checks |
|---|---|
| `crates/*/tests/` | Integration tests and their fixtures. None is among the inputs Cargo lists for the `trovato` binary (`target/debug/trovato.d`) or for the eleven plugins the seeded site installs (`target/wasm32-wasip1/release/<plugin>.d`). The specs name two such files in comments and read none. |
| `crates/kernel-test-common/src/` | A development dependency only: not in `cargo tree -p trovato-kernel -e normal,build`, and not among those inputs. |
| `verification/`, `deploy/`, `docs/` but `docs/admin/`, `changelog.d/`, `upgrading.d/` | Not among those inputs (a unit test of the kernel includes `verification/schema.txt`, the binary does not), and neither the jobs, their scripts, the seed scripts and their fixtures nor the specs read them. |
| `*.md` at the root of the repository | The same. A crate's README is not on the list: two are compiled in. |
| `.cargo/advisory-db-pin` | Read by the security audit's scripts alone. |

Two entries of the themes' list are not here. The seeded site installs compiled
plugins (`tests/admin-a11y/scripts/seed-plugins.txt`), so `plugins/*/src/` can
change it. `tests/admin-a11y/routes.mjs` takes the pages to open from
`docs/admin/inventory.md`, and `aria.spec.mjs` names `docs/admin/screen-reader/`,
so nothing under `docs/admin/` skips the checks. A unit test follows the jobs,
every script they run and the specs with their imports, and fails when one of them
names a path on the list outside a comment. To add a path, bring what the themes'
list asks for, with the plugins' inputs too.

`light` stays because many of the specs run in it alone. `rtl` was chosen on
2026-12-30 by reading every run of a pull request or `main` in which these checks
failed since they began on 2026-11-25: all runs of the last ten days, and before
those all that failed or were cancelled, 1,837 runs in all.

| Mode | Runs that failed an accessibility check on a page `light` passed | What it was |
|---|---|---|
| `rtl` | 6, of two pull requests | Buttons whose name lacked their visible text, on `/admin/system/ai` (B409b); links under 24 px too close together, on a stage's page (B430). Markup and wording: no stylesheet had changed at B430's failing commits, and B409b's fix was the text. |
| `narrow` | 1 | Every page scrolled sideways (B431). That pull request changed `admin.css` and `base.css`, so it would still check all four. |
| `dark` | 0 | |

`rtl` also failed alone in seven runs for reasons that are not accessibility: a
form that timed out (6) and a rate limit. So what a pull request without a
stylesheet can no longer show is mostly a page that scrolls sideways at 320 px,
the menu of a narrow screen, and a contrast that only dark colors break. `main`
and the nightly run show it.

The job `admin-a11y-modes` and the parts are skipped only on the answer `none` of a
`changes` job that succeeded. `a11y-kernel` is built all the same, and the job
`Admin accessibility` still runs: it passes then only when that kernel passed and
both the others were skipped, and its summary says that nothing was checked, and
why. A part that was skipped for any other reason fails it.

Otherwise `admin-a11y-modes` takes the answer and names the parts
(`scripts/ci-admin-a11y-modes.sh`); one it cannot read, that names a mode the
checks do not have, or that lacks `light` or `rtl`, is every mode. It is a job of its own so that `a11y-kernel`,
which the theme checks and the Cluster job wait for too, never waits for
`changes`. The job `Admin accessibility` works the modes out again
(`scripts/ci-admin-a11y-result.sh`), holds the parts' reports to exactly the
tests of those modes, and names in its summary the modes to check and those left
to `main`. Its last line there, that the modes were checked, is written only when
every part passed and every test was counted.

**The second pass** runs when a changed path is under
`crates/kernel-test-common/`, `scripts/`, `.config/`, `.github/` or
`crates/ci-tools/`: the shared fixture and the CI, which both passes stand on.
Every other pull request runs each integration test once.

### The Pagefind Harness and the release build

Until B575cf both ran on every pull request, about 30 runner minutes together. In
the 600 newest CI runs before it neither failed once. In the failed runs read back
to 2026-12-03, `Build` failed on four pull requests' runs, and another job showed
the same error each time. The harness failed in 22: once on a download, once on a
kernel that compiled nowhere, and 20 times on what it alone shows. Nineteen of
those were its own lock file, stale after a dependency changed, and one a field
added to a struct in `cron/`. Each of the 20 changed a path that still runs it.

**Pagefind Harness** ([what it proves](design/incremental-search-index.md#the-harness))
runs when a changed path is one of these (`runs_the_harness` in the rule):

- `crates/pagefind-harness/` and `crates/search-index/`;
- `crates/kernel/src/search/`, the files of `crates/kernel/src/cron/` that build
  the index, and the other kernel files that code calls to choose an item's text,
  fields and comments and to write a field as text (`HARNESS_FILES`). Unit tests
  read what that code calls and what `cron/` holds, and fail on a file that is
  neither on the list nor named there as left out. Left out are the item service,
  which decides what a visitor may see from a database the harness's tests do not
  have, plain types, what a page draws around a field's text (scripts, widths,
  maps), the files a plugin declares its display in, and the scheduled work that
  is no search (`cron/tasks.rs`, `cron/tap_turns.rs`);
- any `Cargo.toml`, `Cargo.lock` or `build.rs`, `rust-toolchain.toml`,
  `clippy.toml`, `.rustfmt.toml`, `.cargo/` but its advisory pin. The harness has
  a lock file of its own, which a new dependency of the kernel makes stale;
- the `Dockerfile` (it names the Pagefind release), `ci.yml`, a script the job
  runs, the Flake gate's tool in `crates/ci-tools/`, or the rule itself.

It also runs when the [Flake gate](#the-flake-gate) selects one of its tests, which
can happen with none of those paths changed: the gate selects a test that shares a
word with a changed helper or fixture. So the rule asks the gate's own selection
(`selected_harness_test`), and a selection that fails runs the job. On a pull
request the gate waits for the harness's artifact only when a test of the harness
itself changed, and its `--or-build` wait ends when the job has ended, skipped or
not, so it never waits for an artifact that will not come.

The harness builds the kernel, so any other kernel change that breaks it (a renamed
function, say) shows on `main` first.

**Build** compiles the kernel with `--release`, and the plugins. It runs on every
push to `main` and every dispatched run. Nothing reads what it makes, and Build
tests builds the same plugins by the same script, which a unit test and
`scripts/ci-check-plugin-build-parity.sh` hold. On a pull request the kernel is
compiled for release only by the Cluster image job, when the change reaches
something that build treats differently ([the list](#the-cluster-jobs-image)).
`./scripts/pre-commit-check.sh --full` still does it locally.

### One pass

Until B575bx every pull request ran the integration tests twice on one database,
to catch a test that leaves something behind and fails the second time. It cost
nothing in waiting when it was added, and two to three minutes a shard; by
2026-12-29 it was six to ten minutes on each of six runners that every open
pull request shares. `main` still runs both passes, and so do a dispatched run and a
pull request that touches the fixture or the CI. On the others, the Flake gate
runs each test the pull request adds or changes on one database, two copies at
once and 20 times when its time budget allows, at least once when it does not
([The flake gate](#the-flake-gate)), and the nightly [flake hunt](#the-flake-hunt) runs both
passes of every test. To have both passes on a branch, dispatch CI on it:
`gh workflow run ci.yml --ref <branch> -f runs=0`.

Each shard works the answer out itself, from its own checkout, while it would
only wait for Build tests (`scripts/ci-test-passes.sh`): a shard that needed the
`changes` job could not start before that job had found a runner. It writes the
number to `passes.txt` beside its timings. Only a 1 there puts the time budgets
in their one pass mode; without it, a missing second pass fails as it always did.
In that mode every limit is the same, and:

- the single pass counts twice wherever a budget counts two;
- a target whose test or total would fail the run on the only pass runs
  again on the same database (the step *Run again what is over a budget*,
  `scripts/ci-rerun-over-budget.sh`), and is then judged by the faster of its
  two runs, like every target on `main`. What only warns does not run again. A
  shard over its wall ceiling runs every target again, and that run's own time is its second pass's. A target that fails when it runs again fails the shard;
- the suite gate, which runs after the shards and has no database to run
  anything again on, holds the single passes, counted twice, to the same
  lines.

This was measured on 2026-12-29 on the 75 newest green runs of both passes, by
giving the gates each run's first pass alone. Every shard, target, slow test and
drift verdict stayed what the two passes gave. The suite read from 0.46% under to
1.64% over the two passes, 0.44% over on average, because the first pass meets a
cold machine. That is why the suite's two lines are 5% and 25% over its
baseline and not nearer.

The weights come from runs on `main` alone, and a shard of one pass is refused
there too (`scripts/ci-complete-timings.sh`).

### The Cluster job's image

The Cluster job (B575by) tests one of two images, with every check it has:

| Image | When | What it holds |
|---|---|---|
| `release` | every push to `main`, every dispatched run, and a pull request that changes something on the list below | The release `Dockerfile`, built by the Cluster image job: 11 to 16 minutes with the dependencies cached, 9 to 20 more without. |
| `prebuilt` | any other pull request | The `Dockerfile`'s own runtime stage around the kernel Accessibility kernel built (dev profile) and the plugins Build tests built. Nothing is compiled. |

A pull request builds the release image when a changed path is one of these:
`Dockerfile`, `.dockerignore`, `rust-toolchain.toml`, any `Cargo.toml`,
`Cargo.lock` or `build.rs`, `.cargo/`, a compose file or `docker/` (what the
compose files mount), `.github/`, a script the two cluster jobs or the
`Dockerfile` run (`RELEASE_IMAGE_FILES`), or the rule itself, which is
`needs_release_image` in `crates/ci-tools/src/changed_jobs.rs`. A unit test
looks up every path in the two jobs and the `Dockerfile`, and in the scripts
those run, and fails when one is a file of the repository that is neither on the
list nor named in the test as data. It follows a path from the root or from
the script's own directory, a variable in front of it or not; one put together
some other way it cannot see. A list of changed files that cannot be read builds
the image too.

It also builds it when a changed Rust file outside a crate's `tests/` names
`debug_assertions`, before the change or after it (`profile_code`): such code is
compiled in one profile and not in the other, so a pull request that edits it
compiles the kernel for release before it merges.

So what a pull request may no longer show is a fault only the release build
brings out while nothing on the list changed: one of the optimized profile, of
Debian's libraries, or of a file `.dockerignore` keeps from the build. It shows
on `main`.

`scripts/ci-cluster-image.sh` makes the `prebuilt` image, and there is no second
Dockerfile to drift: it builds the same file with two stages replaced
(`docker buildx build --build-context`). `builder` becomes a directory with the
kernel, the plugins and the committed plugin sources where the real stage leaves
them, and `runtime-base` becomes `ubuntu:26.04`, by digest from the
[CI mirror](#where-cis-images-come-from): the kernel is linked on the runner,
whose C library is newer than Debian bookworm's. The script refuses a
kernel built from another commit, a missing artifact, and any set of plugins but
the one the `Dockerfile` builds, which `scripts/ci-image-plugins.sh` reads from
that file. It then starts the kernel once with `--version`.

**When `ubuntu-latest` moves to a newer release** that start fails, naming the C
library version it lacks (`GLIBC_...`), on every ordinary pull request. Move the
base with it: the new release's digest in `MIRROR_IMAGES`
(`.github/workflows/ci-image-mirror.yml`), the mirror workflow run on the
branch, and `RUNTIME_BASE` in the `cluster` job.

The job starts when the jobs it takes something from have ended (`needs`), and
does not poll for their artifacts as the Test shards do. A shard overlaps two
minutes of its own setup with the wait, and the run ends on the shards. This job
has under one minute of setup and ends well before them either way, so polling
would hold a runner idle for 5 to 10 minutes to save one that nobody waits
for. It runs whatever those jobs ended as, because a skipped job counts as passed:
its first step (`scripts/ci-cluster-source.sh`) fails it at once and names the
job that built nothing.

`cluster_test` itself is built by Build tests, after the upload the shards wait
for, so it costs their path nothing; the Flake gate takes the same artifact
(`prebuilt-cluster-test`). The image's plugins (`prebuilt-image-plugins`) come
last, and on pull requests alone.

### The Rollback job's programs

The Rollback job compiles nothing either (B575by). The test,
`previous_release_serves_on_this_schema`, and this change's kernel are in Build
tests' `prebuilt-tests`; `scripts/ci-rollback-test.sh` runs that one test by its
exact name and fails unless its output shows that the previous kernel ran.

The previous release's kernel is the same commit in every run until the next
tag, so it is an entry of the Actions cache, `previous-kernel-...`. Its key holds
the tag's commit, the toolchain, the runner's operating system and the hash of
`scripts/ci-build-previous.sh`, which builds it and strips its debug symbols.
Only `main` saves it, and every run restores it. A restored program is used only
when the commit beside it is the tag's and its own `--version` is the tag's
release; else it is built. On a miss, the first run after a
tag or after an eviction, the job builds it, 9 to 13 minutes. While no tag
qualifies the previous commit is used instead; that is another commit in every
run, so it is built each time and never cached.

### Kubernetes schemas

The Kubernetes manifests job checks `deploy/kubernetes/`, and the
infrastructure checks the manifests of `deploy/aws/`. Both run
`scripts/kubeconform.sh`: kubeconform in strict mode against the schemas in
`deploy/kubernetes-schemas/`, with no download. They are copied from the one
upstream commit named in `COMMIT` there, and the check fails if a file differs
from `SHA256SUMS` (source and licence: `SOURCE.md` there).

A manifest of a kind with no schema there fails the check, which names the
missing file. If the kind and `apiVersion` are right, add it and commit what the
script wrote:

```sh
./scripts/refresh-kubernetes-schemas.sh job-batch-v1.json
```

To take newer schemas, move every file to a later commit of
[the schema repository](https://github.com/yannh/kubernetes-json-schema), then
run both checks:

```sh
./scripts/refresh-kubernetes-schemas.sh --commit <full commit SHA>
```

With no argument the script fetches every listed file again, which undoes a
local edit or deletion. To drop a schema no manifest needs any more, delete the
file and its line in `SHA256SUMS`. A custom resource has no schema upstream;
`scripts/ci-infra-check.sh` skips the five it knows by kind (`SKIP_KINDS`), and
the summary line counts them.

### Site manifest changes

A deploy or a rollback commits new image digests to `deploy/aws/sites/<site>/`,
and no Rust code or image is built from that directory. So `ci.yml` and
`docker-publish.yml` exclude `deploy/aws/sites/` as they do Markdown, and
`.github/workflows/site-manifests.yml` runs on it instead:

- **Infrastructure**: `scripts/ci-infra-check.sh`, through the reusable
  workflow `infrastructure.yml`, which `ci.yml` calls on every full run too, so
  the tools' versions and checksums are in one place. Among its checks, the
  committed manifests hold no `${NAME}` placeholder and pass kubeconform in
  strict mode, as the ones rendered from the fixture do. Its downloads (the
  two tools, each `tofu init`, `tflint --init` and the images) are tried
  three times in all, through curl's own retry and `scripts/ci-retry.sh`,
  and every `tofu init` shares one provider cache, so the AWS provider is
  fetched once per job. kubeconform's schemas are in the repository
  ([above](#kubernetes-schemas)). A check that fails is never tried again.
- **Provenance comments**: `scripts/provenance-check.sh`, which reads every
  tracked file.

Three other guards read that directory and need a macOS runner or a Rust build:
the bash 3.2 check, `ci-check-no-new-python` and `site_word_guard_test`. The
infrastructure checks refuse what each would find there: any file but `.yaml`
and `.yaml.template`, a first line starting `#!`, and the word "blog" outside
`trovato.blog` and `trovato_blog`. A new test or guard that reads
`deploy/aws/sites/` has to run in `site-manifests.yml` too.

| The pull request changes | "CI is green" means |
| --- | --- |
| Only `deploy/aws/sites/`, with or without Markdown | Site manifests (both jobs), Attribution and the Flake gate pass. There is no `CI` run to wait for. |
| `deploy/aws/sites/` and anything else | The above, and the whole `CI` run. The infrastructure checks run in both. |
| Nothing under `deploy/aws/sites/` | As before: the `CI` run, Attribution and the Flake gate. |

A Markdown file that `ci.yml` lists by name (a test reads it) counts as
"anything else". The Flake gate and Attribution are the required checks and
have no path filter. The gate selects no test for such a change, so it does
not wait for a `CI` run. Site manifests is not a required check, because it does
not report on other pull requests: look at it before merging.

Only `deploy/aws/sites/` is excluded; the rest of `deploy/` runs the whole
`CI`. `ci-check-site-manifests` (`crates/ci-tools`, run by
`scripts/ci-scripts-test.sh`) fails when a filter of `ci.yml` drops or widens
the exclusion, or when `site-manifests.yml` stops covering the directory.

### Compile once

Until B219 every Test shard compiled: shard 1 the library unit tests, shard
2 the binary targets', shard 3 the doc tests, and each its own share of the
integration targets as one bundle. That was five to ten of each shard's 17
to 27 minutes, and four runners compiled the kernel library and the test
fixture four times. Now:

- **One build of the integration targets.** `PREBUILD` gives
  `scripts/ci-test-shard.sh` every target, not one shard's, and it builds
  the kernel's bundleable ones as `ci_shard_bundle_all_1` to `_N`
  (`BUNDLE_PARTS`, the smaller of the runner's `nproc` and 4, round robin in name order), the
  others as their own binaries, in one cargo invocation, and writes the manifest:

  ```text
  bundle <executable>                          one line a bundle
  module <target> <executable>                 a kernel target and the bundle that holds it
  test <package> <target> <executable> <dir>   a target outside the bundles, and its package directory
  bin <executable>                             a binary the tests start (CARGO_BIN_EXE_<name>)
  ```

  One bundle a core up to four, not one: rustc checks a crate on one core, so one
  bundle of every target held one core for minutes while the runner's
  others idled. Measured locally, one bundle took 156 s of wall time for
  206 s of CPU and 9.7 GB at its peak; four took 48 s for 226 s and 3.3 GB.
  The number is 4 on GitHub's runners and on the self hosted one (why not
  its 8: "Build tests on the self hosted runner", below), whatever the shard
  count, so the build does not depend on how the tests are shared out.
- **Shards that only run.** `PREBUILT` runs the shard's targets from the
  binaries the manifest names: the same partition, each kernel target in a
  process of its own from the bundle that holds it with its `--exact` test
  names, each other target from its binary in its package directory, as
  `cargo test` runs it. Nothing is built. A target of the shard that the
  manifest does not name fails the shard, so a shard cannot quietly run
  none of a target's tests. The binaries run where they were built: their
  paths, `CARGO_MANIFEST_DIR` and `CARGO_BIN_EXE_<name>` are compiled in,
  and every job of a run checks out at the same path, so the artifact is
  unpacked over the shard's own checkout.
- **The unit and doc tests in jobs of their own.** The job that compiles
  them runs them in a minute or two, so a nextest archive handed to a shard
  would only have put their compile on the shards' path. Doc tests are
  compiled when they run (stable rustdoc cannot keep them), so they cannot
  be built ahead at all.
- **The shards start with the workflow.** A job that `needs:` another joins
  the runner queue when that one finishes, behind every job of every run
  that started meanwhile: on B219's first run the six shards waited 1.7 to 9
  minutes for runners after the build was done. So the Test job does not
  need Build tests: each shard sets up and then polls the run's artifacts
  for `prebuilt-tests` (stopping with Build tests' own conclusion if that
  ends without one). For a second or so as Build tests' upload finishes,
  the listing's count and its list of artifacts can disagree, and an API
  call can fail; both are asked again on the next poll, not read as an
  expired artifact (B575y, [the cause](design/ci-flakes-2026-12/b575y-cause.md)).
  The artifact is kept a day, then removed from the list: re-running only a
  failed shard reuses it within the day; after that the shard waits until
  its step's timeout and then says to re-run all jobs, which builds it again. A waiting shard holds its
  runner; measured against `needs:`, the shards still finished sooner.

`scripts/ci-test-shard.sh` with neither variable set builds and runs a
shard by itself, as it always did; that is what a local run, the Coverage
job and the flake hunt use.

**The shard count** is the Test job's matrix, `shard: [1, 2, 3, 4]`,
the one place it is set: `TOTAL_SHARDS` (the partition), the job names and
the Test time budgets job read it as `strategy.job-total`. To measure
another count, change that list on a branch and push; "Where a Test shard's
minutes go" below has the counts B219 measured. The flake hunt keeps its own
four shards: it builds its own share, as a shard did before B219, and runs
it many times, and a schedule runs no Build tests to hand it binaries.

**Disk.** One runner linking every test binary once ran out of space, which
is why the Test job was sharded in the first place. Build tests links far
less than that: four bundles, not ~400 binaries of ~170 MB, and ten others.
It added about 6 GB to `target/` on B219's runs, on runners with a 145 GB
volume and 87 GB free before anything was deleted. It still starts the
reclaim of the preinstalled toolchains in the background, waits for it only
on a runner with under 40 GB free, and prints the free space at the end.

### What the kernel library costs to compile

Every bundle links the kernel library, so nothing of the integration tests
compiles until rustc has finished its front end over `trovato-kernel`, and
that front end runs on one core. On 2026-12-29 it was about 60% of the build
on the self hosted runner, whose other cores waited for it. In the week before,
it had grown from 402 to 456 s and the whole build from 639 to 773 s, on a
machine with nothing else to do; the kernel's source had grown by the same
fifth. A job that shares the machine with another run's took 743 s, then
1022 s, and more of them shared it. (Medians over 704 builds, 2026-12-22 to
2026-12-30.) No slot had gone cold and nothing was built twice.

**What the time was.** Over half the front end was one question, asked again
and again: is this future `Send`? A route needs its handler's future to be,
and rustc answers by walking the future's type: every `async fn` it awaits,
and theirs, down to the database driver. While it collects what to generate
code for it asks this about twenty times for each route, once for every layer
axum wraps around a handler, and keeps no answer between them. With about 550
routes that all load a session, check a permission and render a page, that is
the same deep tree thousands of times over. On a Mac, 139 of 242 s; type and
borrow checking, which grow with the source alone, were 70.

**What ends it.** A type that says it is `Send` is not walked:

- `routes::routing::{get, post}` stand in for axum's. They erase the type of the
  handler before axum's layers see it, so those are compiled once and not for
  each route. A chained method is axum's own, so its handler is erased where it
  is named: `get(list).post(save.erased())`. A new route is written the same way;
  without it the route works too, and costs more.
- `crate::shallow::shallow` boxes the future of a function that many routes
  reach and that reaches far itself (rendering an admin page, checking a
  permission, saving an item). Each is a short function around
  `<name>_boxed`. A batch is boxed once, not for each of its items.
- A method of an `#[async_trait]` impl whose `self` holds the services has the
  form the macro would give it, with no `async` block of its own
  (`DirectConfigStorage::save`). The lifetimes of such a method carry bounds, and
  rustc keeps no answer between two of those: each walked every service again,
  up to two seconds for each of eight methods.
- The test fixture's `run_test` asks for no `Send` at all: it only blocks on
  the future. Half of a bundle's front end was that proof, for each test.

| rustc over the kernel library, on a Mac | Time |
|---|---|
| before | 242 s |
| the functions boxed | 159 s |
| the routes erased | 180 s |
| both | 142 s |
| and the chained handlers and the trait methods | 116 s |

**What a request pays.** One small allocation for each boxed call, counted on
2026-12-30 with a counting allocator, debug build, before and after:

| | Allocations before | After |
|---|---|---|
| `GET /health` | 664 | 665 |
| `GET /user/login` | 4,408 | 4,412 |
| `GET /` | 3,198 | 3,201 |
| `GET /admin/content` | 10,760 | 10,780 |
| `GET /admin` | 13,403 | 13,412 |
| one call of a plugin's tap | 46 | 47 |
| an access check of 1,000 items | 12,008 | 12,009 |

The bytes went down on every page (1.55 to 1.54 MB on `/admin`), and the times
differ by less than two runs of one version do.

**When it is slow again.** Build the integration tests over
`WARN_OVER_SECONDS` (ci.yml) and the step warns and names its slowest parts,
from Cargo's own timing report; it never fails. The library's time "before its
dependents start" is the front end. To see inside it, on a nightly toolchain or
with `RUSTC_BOOTSTRAP=1`, for a measurement only:

```sh
cargo rustc -p trovato-kernel --lib -- -Ztime-passes
cargo rustc -p trovato-kernel --lib -- -Zself-profile=/some/dir -Zself-profile-events=default,args
```

`monomorphization_collector_graph_walk` far above `type_check_crate` is this
problem again. In the profile (read with `summarize` from rust-lang/measureme)
the `codegen_select_candidate` and `normalize_canonicalized_projection` keys
name the futures it goes through: box the deep one most of them share.

**Measured and not used:** rustc's parallel front end (`-Zthreads=8`: 242 to
124 s on the old code) needs an unstable flag, so a compiler that CI would
otherwise not run; it is worth another look when it is stable. A faster linker
has nothing to win, since linking is a second or two of a bundle's build.
Splitting the kernel into crates would let its parts compile side by side, and
is a change to the kernel's design, not to CI.

### The hand over

Build tests packs its binaries, the manifest and the plugins into one zstd
tarball, and every shard waits for the upload. The self hosted runner uploads at
about 6 MB/s, so 60 MB is ten seconds of every shard's wait. One build, 4.5 GB
unpacked, on the self hosted runner (8 cores) and on GitHub's (4):

| `zstd -T0` | Artifact | Self hosted | GitHub's |
|---|---|---|---|
| `-3`, before | 815 MB | 5 to 9 s | 8 s |
| `-9` | 715 MB | 29 to 31 s | 33 s |
| `-3 --long=31` | 590 MB | 53 to 58 s | 11 s |
| `-3 --long=31`, a table of 8 MB (used) | 668 MB | 8 to 9 s | 9 s |
| `-6 --long=31`, a table of 8 MB | 616 MB | 20 to 27 s | not measured |

`--long=31` gives zstd a window of 2 GB. Each of the four bundles holds a copy of
the kernel, some 900 MB apart, which the usual window of a few MB never sees.
Finding the copies takes a table of what was seen, and the self hosted runner's
memory is slow at 128 MB of it, zstd's own choice; with 8 MB
(`ldmHashLog=20,ldmHashRateLog=11`) the smaller file is free. Whoever unpacks must
allow the same window and may use that much memory while it does, so every job
unpacks with `scripts/ci-unpack-prebuilt.sh`; `scripts/ci-scripts-test.sh` fails
a workflow that downloads the artifact and does not, or that touches the tarball
in another way.

**What it all came to** (2026-12-30, the self hosted runner, each build after a
one line edit in the kernel library, before and after by turns on one slot;
other runs' jobs shared the machine during all six):

| | Build | CPU | Pack | Upload | Artifact | The three steps |
|---|---|---|---|---|---|---|
| before | 987, 1053, 1063 s | 2310, 2604, 2474 s | 10, 10, 19 s | 139, 174, 120 s | 816 MB | 1136, 1237, 1202 s |
| after | 579, 520, 636 s | 1830, 1638, 1680 s | 12, 12, 16 s | 120, 113, 119 s | 665 MB | 711, 645, 771 s |

On GitHub's runner, one build of each at the same time: build, pack and upload
625, 10 and 12 s before, 359, 7 and 7 s after.

Those are three steps of the job, not all a shard waits for. Before the build
the job claims its slot and builds the plugins (a median of 28 s from the job's
start to the build, 65 s at worst in nine of ten), so on the self hosted runner
the artifact was ready a median 987 s after the job started (192 jobs, 2026-12-27
to 2026-12-30; one in ten over 1196 s). The first run of the new build on a pull
request had it ready after 865 s, on a machine shared throughout. Then each shard
downloads and unpacks it, on GitHub's runners whichever one built it: 7 to 45 s
and 9 to 16 s in that run, 8 to 57 s and 8 to 22 s in three runs of the old
artifact. The smaller file saves a shard a second or two there; what it waits
for is the build.

Not used: **stripping the symbol tables**, another tenth off the size. With line
tables only, the symbol table is what names most functions, and a failed test's
backtrace on a shard would print `<unknown>` for them.

Nor **one artifact for each bundle**, or uploading a bundle as it finishes. Every
shard has targets in every bundle, so each would fetch all four, and the four
finish within seconds of each other. Tying bundles to shards would make what is
built depend on how the tests are shared out.

### Build tests on the self hosted runner

Build tests is the critical path: every Test and Coverage shard and the
Flake gate wait for its `prebuilt-tests` artifact. On GitHub's runners it
took a median 9.4 minutes and queued up to 18.5 more behind the account's
limit of 20 jobs at once. So it can run on `ks-amd64`, a self hosted scale
set of ephemeral 8 core pods with a persistent cache volume at `/cache`
(the runner image is `images/trovato-ci-runner/` in the k3s repository).
Nothing else moves, and the artifact is the same, so no shard can tell
where it was built.

**Where it runs.** `runs-on` in ci.yml picks `ks-amd64` only in this
repository, and only for Jeremy's own pushes to `main`, dispatches and pull
requests from a branch of this repository, while the repository variable
`TROVATO_SELF_HOSTED` is `on`; or for one dispatch with the
`build_tests_runner` input set to `ks-amd64`, a one off test
(`gh workflow run ci.yml --ref <branch> -f build_tests_runner=ks-amd64 -f runs=0`).
Everything else goes to `ubuntu-latest`, pushes to `main` by anyone else
included, the advisory pin bump bot (`trovato-pin-bump[bot]`) among them:
the hook below refuses any actor but `jeremyandrews`, so such a push sent to
`ks-amd64` would fail Build tests and every shard waiting for its artifact,
as the bot's merges did until S25j gave the `push` clause the actor test
the other clauses had. The expression only routes: a pull request can
rewrite it. The control is the runner's job started hook,
which fails any job before its first step unless the repository, the
event (push, pull request, dispatch), the actor, the triggering actor and
the sender are right, a pull request is from a branch of this repository
and a push is to `main`. `scripts/ci-check-self-hosted-triggers.sh`, run
by `scripts/ci-scripts-test.sh`, fails CI if any workflow both runs on
`pull_request_target` and names `ks-amd64`. `ci-check-self-hosted-actor` (in
`crates/ci-tools`, run by the same script) fails it if any `runs-on` names
`ks-amd64` outside an expression, or by an expression that can come out as
`ks-amd64` without `github.actor == 'jeremyandrews'`; it cannot see a
runner taken from a context value alone, such as `${{ inputs.runner }}`.

**How the job differs there.** The first step runs the image's
`/opt/pozza/claim-slot.sh`, which claims one of three persistent slots on
`/cache`, checks the commit out in it, installs the toolchain
`rust-toolchain.toml` pins (with `wasm32-wasip1`) and keeps `target/` warm
between jobs; the step prints `/cache`'s owner and mode and `nproc` before
it, and how long the claim took after it, with a warning over 5 minutes. The test binaries carry their build's paths (`CARGO_MANIFEST_DIR` and
`CARGO_BIN_EXE_<name>` are compiled in) and the shards run them at
`/home/runner/work/trovato/trovato`, so the next step copies the slot's
sources to that path with their times, links `target/` there to the slot's
(Cargo keeps the link's path, so the compiled in paths are the hosted
ones), and writes it to `$GITHUB_ENV` as `TROVATO_BUILD_TREE`. The builds
and the pack run there (`working-directory: ${{ env.TROVATO_BUILD_TREE || '.' }}`,
which is the workspace on a hosted runner). Checkout, the disk reclaim and
its wait, `dtolnay/rust-toolchain` and both cache steps run only on hosted
runners: there is no sudo there, the slot is the toolchain and the cache,
and a self hosted build must never save the rust-cache key the hosted jobs
restore.

**Four bundles there, not eight.** `BUNDLE_PARTS` is the smaller of `nproc`
and 4 everywhere. Each bundle links its own copy of the kernel, and the
self hosted runner uploads at 3 to 5 MB/s, so the artifact's size is minutes
of the job. Measured on one slot on 2026-12-22, each build after a one line
edit in the kernel library ("The hand over", above, has today's times and sizes):

| Bundles | Integration build | Pack | Upload | Artifact |
|---|---|---|---|---|
| 8 | 651 s | 16 s | 302 s | 1.24 GB |
| 4 | 679 s, 702 s | 10 s, 10 s | 167 s, 160 s | 0.73 GB |

**Incremental compilation stays off there** (`CARGO_INCREMENTAL: 0`, as in
every job). It was measured, because `target/` outlives the job. Every build
below recompiled the kernel, on the same slot; the last column is what the
slot had built just before, which matters only to an incremental build:

| Bundles | Incremental | Integration build | CPU | Artifact | After |
|---|---|---|---|---|---|
| 8 | off | 651 s | 1816 s | 1.24 GB | anything |
| 8 | on | 109 s | 288 s | 1.24 GB | the same commit, one line edited |
| 4 | off | 645 to 702 s (4 builds) | 1525 to 1754 s | 0.73 to 0.74 GB | anything |
| 4 | on | 84 s | 188 s | 0.74 GB | the same commit, one line edited |
| 4 | on | 283 s | 743 s | 0.74 GB | an earlier push to the same pull request |
| 4 | on | 763 s | 1783 s | 0.74 GB | a commit about 12 pull requests older |
| 4 | on | 594 s, then 758 to 829 s (5 builds) | 1408 s, then 1511 to 1738 s | 0.74 GB | another branch |

The six builds in the last row, and the one after an earlier push, replay
the commits one slot really built that day, in their order. (Between the
first of them and the build before it, a build with incremental compilation
off was started and cancelled.) Other jobs shared the machine during most of
them, so compare their CPU time, not their wall time. The artifact is the
same size either way.

So the gain is large when a slot builds the same branch twice running. After
a different branch or a distant commit there was none on average: 1646 CPU
seconds over those seven builds, 1629 over the four without it. And that is
the usual case: the slots are shared, and on
2026-12-22 only 2 of 42 kernel builds followed a build of the same branch in
their slot. The incremental data also added 13 GiB to `target/`, which the
slot script deletes whole over 40 GiB. It would be worth another look if a
slot were ever tied to a branch.

**A cold slot takes the job up to about 24 minutes.** Measured on
2027-01-01 from empty target directories, the same sources one build after the
other on a runner that shared its machine, in both orders (B686):

| Run | Dev profile | Plugins | Integration build | CPU |
|---|---|---|---|---|
| 53110312728, first | Before B686 | 49 s | 894 s | 4613 s |
| 53110312728, second | With the crates B686 optimizes | 51 s | 991 s | 4930 s |
| 53086527769, first | With the crates B686 optimizes | 100 s | 1144 s | 5438 s |
| 53086527769, second | Before B686 | 58 s | 1001 s | 5371 s |

The claim, the pack and the upload are about 170 s more, so a cold job took 18.5
to 20.5 minutes before B686 and 20 to 23.5 with it. Some did not fit the job's
limit of then, 21 minutes; it is 60 since B691 ("The budgets", below). Two pairs
cannot say how much of the difference is B686's. On a machine with 32 cores the
integration build took 1331 and 1418 s of CPU time with the profile before, and
1350, 1353 and 1455 s with this one: 1% more on average, where the same sources
differ by 7% from one build to the next. Optimizing the two `sqlx` crates at level
1 instead of 3 saved nothing (1373 and 1402 s). What would end cold builds is a slot that
never starts empty, such as one seeded from another slot's `target/`, and that is
the runner image's `claim-slot.sh`, not this repository's.

**Rollback.** Set `TROVATO_SELF_HOSTED` to anything but `on`, or delete
it, and every run goes back to `ubuntu-latest` at once; reverting the pull
request that added the routing (S25d) removes the path altogether.

### Where CI's images come from

Every container image a workflow names, every service container, the
Cluster build's base images and builder, and the cluster's own images, comes
from the project's own registry, `ghcr.io/jeremyandrews/ci-mirror/<repo>:<tag>`,
pulled with the workflow's own `GITHUB_TOKEN` (B620). Three images that
scripts pull keep their publishers' registries (MinIO, tflint and Trivy;
see the end of this section). Anonymous pulls fail for reasons that have nothing to
do with the change under test: Docker Hub's token service answered 504 or
rate limited the runner (B575g), and Amazon ECR Public, which CI used next,
caps anonymous downloads at 500 GB a month per source IP. GitHub hosted
runners share IPs, so jobs failed with `toomanyrequests: Data limit
exceeded`, and rerunning did not help.

The mirror holds the service containers' `postgres:16`, `redis:7` and
`pgvector:pg16`, the Cluster compose file's `pgvector:pg17`, `redis:7-alpine`
and `haproxy:2.9-alpine`, the BuildKit builder the Cluster image job's
`docker/setup-buildx-action` starts (`buildkit:buildx-stable-1`), the
Dockerfile's two base images at the digests it pins (`rust:1-bookworm` and
`debian:bookworm-slim`), and the base of the Cluster job's own image, pinned too
(`ubuntu:26.04`). Each copy carries every architecture its source has
and the source's manifest digest, so the image build's
`BASE_REGISTRY=ghcr.io/jeremyandrews/ci-mirror` resolves the same `@sha256`
pins the Dockerfile names. The images and versions are the ones CI used
before; only where they come from changed.

How a workflow pulls from it:

* a `services:` container names `ghcr.io/jeremyandrews/ci-mirror/<repo>:<tag>`
  with `credentials:` of `${{ github.actor }}` and
  `${{ secrets.GITHUB_TOKEN }}`;
* a build, a builder image or a `docker run` follows a `docker/login-action`
  step for `ghcr.io` in the same job;
* the job (or the whole workflow) is granted `packages: read`;
* the Cluster job starts `docker-compose.cluster.yml` with
  `.github/docker-compose.cluster.ci.yml` laid over it, which names the
  mirror's copy of each image the compose file pulls. The compose files keep
  their public registries for a local run: the mirror is CI's, and holds
  only what CI pulls.

**The list.** `MIRROR_IMAGES` in `.github/workflows/ci-image-mirror.yml` is
the one list of what the mirror carries, one image a line as Docker Hub names
it (`library/postgres:16`, `pgvector/pgvector:pg16`, and
`@sha256:<digest>` for a pinned copy). The copy is named by the last part,
`ci-mirror/postgres:16`. The workflow copies an official image (`library/`)
from ECR Public, or from Docker Hub when ECR Public refuses, and any other
image from Docker Hub, its publisher's registry; four tries with growing
pauses, so one source's limit does not stop it.

**Adding an image.** Add its line to `MIRROR_IMAGES`, push the branch and run
the mirror workflow on it (`gh workflow run ci-image-mirror.yml --ref
<branch>`), and wait for it to finish; then name the copy in the workflow,
with `credentials:` and `packages: read` as above. In that order: a pull
request naming a copy the mirror does not have yet fails at its first pull.

**Refreshing.** The workflow runs every Monday, so a moving tag such as
`postgres:16` follows its upstream's patch releases, and by hand with
`gh workflow run ci-image-mirror.yml --ref main`. A copy already at the
source's digest is left alone. A Dockerfile digest bump goes in the same
pull request as a change to its `MIRROR_IMAGES` line, and the mirror
workflow runs on that branch before CI can pull it.

**The guard.** `ci-check-image-registries` in `crates/ci-tools` (run in the
Format job and by `scripts/pre-commit-check.sh`, see "How the guards run"
below) holds every file under `.github/` (the workflows, the composite
actions, the Cluster override) to the mirror: an image that is not
`ghcr.io/jeremyandrews/ci-mirror/<repo>:<tag>` fails, as does one the
mirror's list does not carry, a digest that is not the list's, a
`BASE_REGISTRY` build argument that is not the mirror, an image named
through a variable (which it cannot check), any `public.ecr.aws` or Docker
Hub text, a job naming the mirror without `packages: read` (its own
`permissions:` replace the workflow's), a service container from the mirror
without `credentials:`, a build or builder image before a login to
`ghcr.io`, and a `docker compose` command that starts the cluster without
the override. It also fails when a `FROM` in the Dockerfile pulls around
`${BASE_REGISTRY}`, when one of its base images is not in the list at its
pinned digest, and when a service of `docker-compose.cluster.yml` that pulls
an image has no copy in the override, or a copy of another image or tag. The mirror workflow is the one file exempt: it
names the sources.

Outside `.github/` the rules are the ones CI had before the mirror. No
compose file or CI script names a Docker Hub image when a mirror of it
exists; an image with no mirror goes on the allowlist (`ALLOWED` in
`crates/ci-tools/src/image_registries.rs`) with the reason (today
`pgvector/pgvector:pg17`, which the compose files use for a local run).
The scripts CI runs that also run on a developer's machine keep their
publisher's own registry, which no anonymous pull limit has failed:
MinIO from Chainguard (`cgr.dev`, `scripts/ci-start-minio.sh`) and tflint
and Trivy from their publishers' GHCR (`scripts/ci-infra-check.sh`). The
production image (`docker-publish.yml`) still builds from Docker Hub by
default, and `deploy/` pulls through its own ECR pull through cache.

### No new Python

New checks and tools are written in Rust, so the compiler checks their
types before they run (B575u); the Python and shell checks from before
stay where they are until each is ported (the flake gate and lint were, in
B575v). `ci-check-no-new-python`, in the same crate and run next to the
image guard, fails when a tracked `*.py` file is not on its allowlist
(`ALLOWED_PYTHON` in `crates/ci-tools/src/no_new_python.rs`, the files from
before the rule, each with its reason), and when an entry names a file that
is no longer tracked, so the list only shrinks. Write a new check or tool as
a binary in `crates/ci-tools` instead.

### The tools coverage pending list only loses lines

`ci-check-pending-list`, in the same crate and run in the same job, fails
when `crates/kernel/tests/tools_coverage_pending.txt` holds a line the base
commit's list does not have (B624a). The Format job's checkout is one commit
deep, so the step fetches the base alone (the pull request's base, the push's
previous commit, or `main` for a dispatch) and compares against it; locally,
`./scripts/pre-commit-check.sh` compares against the merge base of `HEAD`
and `origin/main`. `tools_coverage_test` holds the rest of the rule: see
`docs/design/tools-coverage.md`.

### A bot owned file changed by hand: a warning

`ci-check-shared-files`, in the same crate, prints a `::warning::` when a
pull request changes `.config/ci-test-weights.txt`, which only the weights
workflow writes (B625). The workflow's own commits, its branch
`ci/refresh-weights` and a refresh merged in from `main` print nothing.
`scripts/changelog-check.sh` runs it, in the Changelog Fragment job: the one
pull request job whose checkout has the whole history, which it needs to
tell the bot's commits from anyone else's. It never fails that job, not even
when it cannot build or run. Beside a changed generated file it prints the
command that writes it; each of those already has a test that fails when the
file is stale, listed in `CONTRIBUTING.md`, "When you merge `main`".

### How the guards run

The binaries in `crates/ci-tools` are built once per job and then called
directly, never through `cargo run`, which ran a Cargo build on every call:
a compile in the Format job, which had no build cache, and a freshness check
of about a third of a second on each of the image guard's 47 cases in the
macOS bash job (B575ad). `scripts/ci-tools-bin.sh`, sourced, defines `ci_tools_build`, which runs `cargo build --locked -p trovato-ci-tools`
and exports one variable per binary (`CI_CHECK_IMAGE_REGISTRIES`,
`CI_CHECK_NO_NEW_PYTHON`) holding the path Cargo reports for it, so it is right
wherever `CARGO_TARGET_DIR` puts the build:

```sh
. ./scripts/ci-tools-bin.sh
ci_tools_build
"$CI_CHECK_IMAGE_REGISTRIES"
```

`scripts/pre-commit-check.sh`, `scripts/ci-scripts-test.sh`,
`scripts/flake-lint.sh` and `scripts/flake-gate.sh` build through it. The
flake gate job runs the flake scripts three times and restores a cache and unpacks prebuilt tests into `target/` between them, so
each run checks the build itself (a freshness check after the first). The
Format job builds in a step of its own, writes the paths to
`$GITHUB_ENV` and runs each guard in its own step, with a `Swatinem/rust-cache`
step saved on main like every other. A failed build leaves every
binary's variable unset, so a guard cannot pass by running a path
inherited from another build or checkout. A new binary in the crate gets its
variable with no change to the helper. It needs `jq`, which the GitHub runners
have.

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

The integration targets build in a single `cargo test` invocation (Build
tests', or a shard's own), so a target in another package
does not rebuild the kernel under different features.

### One bundle per shard

Every `trovato-kernel` integration target is its own test binary to cargo,
and a local `cargo test` builds and runs it that way. `scripts/ci-test-shard.sh`
compiles a shard's kernel targets into one binary instead, and runs each
target from it on its own (B488). Since B219 the Test job's shards run from
Build tests' four bundles of every target instead ("Compile once", above),
which are generated and run the same way; a shard that builds its own (a
local run, the flake hunt) works as below.

- It writes `crates/kernel/tests/ci_shard_bundle_<shard>.rs`, one
  `#[path = "<the target's source>"] mod <target>;` per target, builds it
  with the shard's other targets, and removes it when it exits (it is in
  `.gitignore`). A module loaded through `#[path]` resolves its own
  `mod common;` against its file's directory, as the target alone does, so
  no test file changes. A target whose name is not a Rust identifier, or
  whose source is not a `.rs` file, runs from its own binary instead. The
  name `ci_shard_bundle` is reserved: a target of that name in another
  package fails the shard.
- Each target then runs in a process of its own, one after another, with
  exactly its tests: the script lists the bundle's tests once (a listing
  that fails or lists nothing fails the shard) and passes the target's names
  with `--exact` (a `<target>::` filter, as a substring, would
  also pick up a target whose name ends in another's). What a test shares a
  process or the database with is what it shared before. The few targets of a
  group share one process ("Groups of small targets", below).
- The output is relabelled as the target's own (`Running tests/<target>.rs`,
  test names without the module prefix), so the timings, the slow test
  budget and `.config/slow-tests.txt` see the names they always did.
- The second pass restores the same file with its first pass modification
  time, so cargo does not rebuild it.
- Each shard has its own file, and its own directory under the target
  directory, so two shards run at once from one checkout do not touch each
  other's; the same shard twice at once is not supported. While the file
  exists, a local `cargo test` of the kernel builds and runs it too.

Every target used to be a crate that compiled the same generic code of the
fixture, axum, sqlx and tokio, and a link of a ~170 MB binary: 3.2 s of a
four core runner each (`@per_target`), over 89 targets a shard. Locally, 39
small targets took 146 CPU-seconds and 17 s to build at `-j4`; the same files
as one bundle 13 CPU-seconds and 8 s. On CI the first passes' building went
from 349 to 568 s a shard (`main` 47877529952) to 48 to 205 s (47890022149).

The Coverage job uses the bundle too, since B575f: under the environment
`cargo llvm-cov show-env` sets, a test process started from the bundle writes
its profile where `cargo llvm-cov report` reads it. Before, it built one
instrumented binary per target, about 95 a shard: 8 to 13 minutes of a green
shard's 21 to 24, some 60 GB of the runner's disk, and the cause of the
shards cut at the job limit in December 2026
(`docs/design/ci-flakes-2026-12/b575f-before.md`). `BUNDLE=0` turns the
bundle off for `scripts/ci-test-shard.sh` run directly; the Coverage shard
always runs it bundled.

### Groups of small targets

Most of a small target's time is starting its app. `.config/ci-test-groups.txt`
names targets that run together in one process instead, so they share one app
(B575ci): one line per target, `<package>::<target> <group>`. A target the file
does not name runs in a process of its own.

- A group is one unit of the partition, so its targets are on one shard, and it
  is compiled into one bundle whatever `BUNDLE_PARTS` is.
- Its tests run in one process with four threads, from one `--exact` list of
  names. Tests of different targets therefore run at the same time.
- `scripts/ci-test-group.awk` holds the results until the process ends and
  prints them target by target, in the lines a target run alone prints. The
  log, the timings, the budgets and `.config/slow-tests.txt` see each test once
  a pass under its own target and name.
- It counts: a test that was listed and did not report fails the shard and is
  named, and so is every test left when the process dies partway.
- The time of the process is shared out by the targets' own test times, so the
  one app start is counted once and spread over the group. The weights are
  these shares, and the partition adds one `@per_target` for the group.
- `ONLY` with one member runs that member alone; with several it runs those in
  one process. The second run of what is over a budget uses it, so one member
  over runs alone and several run together. The Flake gate runs a changed test
  outside the group. The flake hunt and the Coverage
  shards run the group as the Test job does. `scripts/test-all.sh` runs every
  target from its own binary, with no group.
- `GROUP_TARGETS=0` runs each member in a process of its own again, on the same
  shard and from the same bundle, to compare the two or to look for a clash.

A target may join when every test in it:

- builds no app of its own: it uses `common::shared_app()`, or needs none;
- makes the rows it asserts on, under names of its own, and counts nothing
  else: no whole listing, no count of statements, events or log lines;
- changes no setting, plugin, language or default role that another test reads,
  no environment variable, and installs no process wide logger;
- spends no rate limit it shares: a request that is counted by address or by
  account comes from an address (`common::test_ip_for`) or an account
  (`common::username`) of its own, since thirty runs of a group fit into a minute
  and ten confirmations a minute are let through from one address;
- runs no cron and no queue, and does not depend on what a shared cache holds:
  a neighbour may fill it or empty it at any time. A test may drop a cache whose
  next reader only fills it again, as `gather_permission_test` does with the
  menu cache.

A lock inside one file (a `static` `Mutex`) keeps the other targets of a group
out of nothing. A `common::SiteLock` does.

To add one: read it against that list, add its line, and run the group 30 times
in a row against one database:

```sh
for n in $(seq 1 30); do
  SHARD=<its shard> TOTAL_SHARDS=6 ONLY="<every target of the group>" ./scripts/ci-test-shard.sh || break
done
```

A name in the file that is no target, or that no bundle can hold, fails the
script before anything is built. When two targets clash, fix the test that
relies on something it does not own, or take its line out; never add a retry or
a sleep.

### Coverage's split

The Coverage job has the Test job's shard count and target weights, and one
thing more: `scripts/ci-coverage-shard.sh` sets `COVERAGE_OFFSETS=1`, under
which `scripts/ci-test-shard.sh` starts a shard at its `@coverage_shard`
seconds of `.config/ci-test-weights.txt` instead of at 0. So a target can be in
different shards of the two jobs; in each, it is in exactly one.

Shard 1 has such a line (B219c). It used to run every library unit test under
instrumentation on top of an equal share of the integration targets, and in
73 runs of 2026-12-22 and 23 it took a median of 20.6 minutes against 16.0 to
17.0 for the other five, and was the slowest in 56. The phases, in seconds,
medians of 40 runs (16 for shards 4 to 6):

| Shard | Unit build | Unit tests | Integration build | Integration targets | Report |
| --- | --- | --- | --- | --- | --- |
| 1 (`--lib`) | 477 | 91 | 45 | 301 | 34 |
| 2 (`--bins`) | 311 | 7 | 53 | 383 | 2 |
| 3 to 6 | none | none | 359 to 399 | 350 to 391 | 2 |

Every shard builds the instrumented kernel library once, shards 1 and 2 in
their unit step and the others in their integration step. What only shard 1
pays is the kernel's library test binary (about 160 s), the 4,000 odd tests
in it, and a report over a profile from each of their processes: 286 s in
all. Shard 2's binary targets cost it about 12 s, so it has no line.

To measure it again, after the unit tests have grown or when shard 1 is off
the others' time, read a few runs' Coverage logs. Each column above is the
time from one line to the next:

| Column | From | To |
| --- | --- | --- |
| Unit build | the watchdog's `phase: unit tests` | its `nextest run starts` |
| Unit tests | `nextest run starts` | `phase: integration targets` |
| Integration build | `phase: integration targets` | `run this shard's targets` |
| Integration targets | `run this shard's targets` | `phase: report` |
| Report | `phase: report` | the watchdog's `the command exited 0` |

Shards 3 to 6 have no unit phase and start at `phase: integration targets`.
Shard 1's time outside its integration targets, less another shard's, is its
surplus; divide it by what a second of weight takes under instrumentation
(the `Integration targets` seconds over the shard's planned load less its
offset, 0.46 in December 2026, as the weights count two passes and Coverage
runs one).

### The database of a CI job

`scripts/ci-database-role.sh` makes the tests' role. In the jobs that run the
integration targets (Test, Coverage, Flake hunt and Flake gate), whose step sets
`CI_DATABASE_TUNING`, it also turns off what only matters to a server that has to
survive a power cut (`fsync`, `synchronous_commit`, `full_page_writes`) and just
in time compiling (`jit`), which spends 200 ms on a query of 5 ms when a
neighbour's rows make a table look large (B686). A CI database lives as long as
its job. Neither changes a plan or an answer, and no test of what survives a crash
exists that could miss them. Every other job keeps the server's own settings.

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

The price is on the library unit tests (shard 1's step until B219, the
Unit tests job's since). The crate is a dev-dependency of the kernel and
depends on the kernel library, and cargo builds every dev-dependency before
a package's unit tests, so the kernel's `--lib` unit test build now waits for
the kernel library instead of building beside it. That step went from about
185 s to about 280 s.

### Four tests at a time inside a target

`scripts/ci-test-shard.sh` sets `RUST_TEST_THREADS=4`, the runner's core
count. Every `TestApp` has a pool of up to 25 connections, opened as its tests ask
for them (B686), against a Postgres allowing 100, and with more threads the busiest targets (`config_storage_test`)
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
workspace's own crates still build unoptimized. So are the template parser's look
at the stack, what a connection to PostgreSQL computes to prove its password and
SHA-256 (B686): a start of the app is mostly those.

Build tests, Unit tests and Doc tests also build with line tables instead
of full debug info (`CARGO_PROFILE_DEV_DEBUG`): backtraces keep their files
and lines, and the build takes a quarter less CPU. A local build is
unchanged.

## Where a new test goes

Nowhere in particular: there is no list to add it to.

- A unit test (`#[test]` in `src/`) runs in the Unit tests job.
- A doc test runs in the Doc tests job.
- A new file in `crates/*/tests/` is found by `cargo metadata`, built by Build
  tests and given to one shard. Until its time is recorded in `.config/ci-test-weights.txt` it is
  scheduled at the `@default` weight. The drift check reports its time as a notice.

An integration target must pass alone on a fresh database: the shard it lands
in, and which targets share its database, change whenever the weights do. If it
needs a plugin's tables, call `common::ensure_plugin_tables`; if it needs a
plugin enabled, enable it; never rely on a target that sorts before it.

A test that needs pgvector asks `common::semantic::pgvector_available` and
returns early when it answers no, so a local database without the extension
still passes. The Test, Flake hunt and Coverage jobs run
`pgvector/pgvector:pg16` and set `TROVATO_TEST_REQUIRE_PGVECTOR=1`, which makes
that call panic instead: in CI a pgvector gated test runs or fails, never
skips (B575k).

Which scope a new test should have, and the lightest tool that covers it, is
in [the test pyramid](testing-pyramid.md).

## Tests that never flake

Thirteen flaky tests were fixed in four days in December 2026 (B575a to
B575m). Each had passed once on its author's machine, merged, and then failed
on `main` or on someone else's pull request. They came from four causes, and
each has a rule. The flake gate (below) runs every new or changed test in the
conditions that expose all four, and two checks read the source for the
causes a reading can see: the flake lint (`scripts/flake-lint.sh`) for a
skip, `scripts/test-temp-paths-check.sh` (B575m) for a fixed temporary path.

1. **A test owns its rows, and cleans them up.** It creates the user, role,
   item, config key, tenant or schema it changes, under a name no other test
   and no second copy of itself will use, and removes it when it ends, pass or
   fail. Never change a shared fixture account or row (the shared anonymous
   author, the stock `page` type). A test that must change site wide state (a
   site setting every request reads) holds
   `common::hold_across_processes(&app.db, "<the state>")` for its whole turn,
   and so does every other test that changes that state: a file level
   `static` mutex with `common::hold_until_cleanup` holds off the tests of one
   process only, and the gate runs two. Helpers: `common::username(prefix)`
   for an account, `common::owned_name(prefix)` for any other row's key,
   `common::create_test_role` for a role, and `common::defer_cleanup` to
   remove what the test made (registered where it makes it). Count or list
   only the rows the test made, never every row in a table.
   A plugin's `plugin_status` row is such a shared state: an app reads it as it
   is built. Enable the plugin and build the app inside
   `common::plugin_turns::in_plugin_status_turns(&[PLUGIN], …)`, and switch it off with
   `common::plugin_turns::switch_plugins_off`.
   A content type several tests share is counted over every process that uses it:
   `common::shared_type::SharedContentType` makes it for the first test and
   deletes it after the last. Never count its users in a `static`, which sees one
   process and deletes the type in the middle of another's test.
2. **A test owns its temporary directory.** `tempfile::tempdir()` gives it one
   that is removed when the test ends, also on a panic. Never a fixed name
   under `std::env::temp_dir()` or `/tmp`: two processes on one machine (two
   local lanes, two copies of the gate) share that directory.
   `scripts/test-temp-paths-check.sh` fails a fixed path.
3. **No wall clock time in a pass or fail assertion.** Runners differ in speed
   by a third and more. A test asserts what happened, not how long it took;
   time budgets live only in the budget steps (`scripts/ci-slow-tests.sh` and
   `scripts/ci-time-budgets.sh`, "The budgets" above). Wait for a condition
   (poll until it holds, with a generous cap that only catches a hang), never
   sleep a fixed time and then assert.
4. **No test depends on order, or on another test's data.** Tests in a target
   run in parallel and, under the gate, in a shuffled order. A test that needs
   a row, a plugin enabled or a cache warmed does it itself; one that needs a
   plugin's tables calls `common::ensure_plugin_tables`. A target passes alone
   on a fresh database ("Where a new test goes").
5. **A test that needs a service extension fails in CI when it is missing.**
   It may skip locally, but only through a switch CI sets: pgvector through
   `common::semantic::pgvector_available` (which panics under
   `TROVATO_TEST_REQUIRE_PGVECTOR=1`), the Pagefind CLI under
   `TROVATO_REQUIRE_PAGEFIND_CLI=1`, the S3 store by asserting that `CI` is
   unset. The flake lint fails a skip (a printed "skip" message) in a
   function that names no such switch, and an extension probe outside one.
   It reads the source, so it is a backstop: a skip that prints nothing, or
   says it otherwise, it cannot see, and the rule still holds.

And no test needs a superuser. The tests connect as a production site does: as a
role that is not one and acts as the owner of the database
([docker-development.md](docker-development.md#the-database-roles)).
`scripts/ci-database-role.sh` makes it in each CI job and fails if it is a
superuser, and so do `database_role_test` and a unit test over the workflows
(`crates/ci-tools/src/database_role.rs`). To write rows past a table's triggers use
`common::triggers`; to read what other sessions run or wait for, or to drop a
database that is in use, `trovato_test_utils::login_role`.

### The flake gate

A red Flake gate fails its pull request, and `Flake gate` is a required check,
so it blocks the merge. Fix the test it names, or the code under it, and push
again; there is no label, variable or retry that lets a red gate through. How
to check `main` with the full selection is at the end of this section.

`scripts/flake-gate.sh` (the `flake-gate` binary of `crates/ci-tools`, whose
module docs in `src/flake_gate/mod.rs` are its specification) selects, by
diff against the merge base with `origin/main` (the working tree included):

- every test function the change adds or changes (a changed line anywhere from
  its first attribute to its closing brace, a line of a string literal
  included);
- every test of an integration test file whose helpers or fixtures it changes
  (any changed line outside a test function), a module a target includes
  (`mod agent_guide;`) counting as part of the target;
- every test of a unit test module whose helpers it changes (each module of a
  file on its own), the tests of a file that use a `#[cfg(test)]` helper
  outside its test modules, and for a test only helper module
  (`#[cfg(test)] mod test_log;`), the unit tests of the package that use what
  changed;
- every test of each integration file that uses an item changed in a shared
  helper (`crates/kernel-test-common`, `crates/test-utils`, `tests/common/`),
  directly or through another helper item that calls it, and those crates'
  own unit tests as above;
- every test of each file that names a changed, added or deleted fixture that
  is not Rust: a data file under `tests/` (by its name or a directory it is
  in) or a test plugin (`plugins/test_*`).

Where code was removed, the lines there now count as changed whatever they
hold, so a statement commented out or deleted between two blank lines
selects its test. A change that only adds or edits comments or whitespace
selects nothing, and nor does
production code outside test modules. Doc tests, the Playwright specs under
`tests/` and the scripts' own tests are not the gate's: their own jobs run
them. It prints the selection, then runs it:

- 20 runs. A run is two processes at once (lanes A and B) of the binary that
  holds the test, on the same database, Redis and system temporary directory,
  as two local lanes or two concurrent jobs on one machine would be; one
  target at a time, its two copies together.
- Each process runs the selected tests with the rest of their target beside
  them (a target over 20 s in `.config/ci-test-weights.txt` runs only its
  selected tests, so twenty runs fit the budget; a unit test, the rest of its
  file's module), at `--test-threads` of the
  machine's cores, in a shuffled order: libtest's `--shuffle-seed`, one per
  lane and run, from one base seed it prints.
- One failure fails the gate, which stops as soon as both lanes of the unit
  (the binary and target) that failed have exited, starting no further unit
  or run, and prints the test,
  whether it was selected or beside the selection, the run, the lane, the
  seed, the whole command that reproduces it and the output; every process's
  output stays in a directory of its own, which it names (in CI, the job's
  `flake-gate-logs` artifact). `FLAKE_GATE_SEED=<base seed>` before the
  printed whole gate command repeats the orders.
- Over 40 selected tests, a printed seeded sample of 40 runs 20 times and the
  rest 5. A test the selection names but the binary does not list fails the
  gate. An `#[ignore]` test, which CI never runs, is named and not run. A few
  new tests take about a minute in CI; a change that reaches every test (the
  fixture's `run_test` plumbing) runs the whole suite five times, which takes
  hours, and so runs whole only without a time budget (below).

There is no label, variable or list that excuses a test: a test that cannot
pass 20 runs of 20 is not ready to merge. A failure beside the selection is
still a failure: either the new test disturbs its neighbour (a shared row, a
global setting), or the neighbour was already flaky, which the output and a
run on `main` tell apart. Fix the test, not the gate.

In CI it is the *Flake gate* check, required for merge, from its own
workflow (`.github/workflows/flake-gate.yml`) with no path filter, so a pull
request CI's Markdown filter skips still reports it. It runs the flake lint
and the gate's own tests (`cargo test -p trovato-ci-tools flake_`), selects,
and stops there in a few minutes, the toolchain and `crates/ci-tools` built,
when nothing is selected; otherwise it waits for the CI
run of the same commit and runs from the binaries that run built, with the
Test job's services and switches (pgvector, the Pagefind CLI, MinIO),
compiling no test:

- Build tests' integration targets (`prebuilt-tests`), as a Test shard does
  (`scripts/ci-wait-prebuilt.sh`);
- and only when the selection needs them, each from the job that already
  builds it, as an artifact of its own uploaded before that job runs any
  test: the root workspace's unit tests from Unit tests
  (`prebuilt-unit-tests`), `cluster_test` from Build tests
  (`prebuilt-cluster-test`, made after `prebuilt-tests` is up), the Pagefind harness from Pagefind Harness
  (`prebuilt-pagefind-harness`). Each job writes its manifest lines from
  cargo's own messages (`flake-gate --manifest-from`: `unit <package>
  <executable>` for a unit test binary, `test ...` as Build tests writes for
  a target), and the gate appends them to Build tests' manifest. None of them
  is in `prebuilt-tests`, which every Test shard waits on.

One of those three the run cannot give (expired after its day, or its job
ended without it) is not an error: the wait prints a notice, the gate prints
`note: the prebuilt manifest has no ...  so the gate builds ...` and builds
those binaries itself with `cargo test --no-run`, as it built every one of
them before (10 to 21 minutes a run, runs 50740777214 and 50700361186), so a
re-run after the artifacts expired still works. When the CI run
was cancelled, the gate ends with an error, whatever that run had uploaded
(B575ar), and on `main`, where a waiting run is dropped when a newer commit
arrives, the error says so ([above](#what-a-new-push-cancels)); the daily run
builds instead. Such a build starts from Build
tests' `Swatinem/rust-cache` entry when `main` has one (only a Build tests run
on a hosted runner saves it), which the gate restores and never saves.
rust-cache hashes every `CARGO` and `RUST` variable into its key, so
flake-gate.yml must set exactly those Build tests has, `RUST_TOOLCHAIN`
included; `ci-check-cache-env` (`crates/ci-tools`) fails when they differ.
The proof that it catches
each cause is
[b575n-gate-proof.md](design/ci-flakes-2026-12/b575n-gate-proof.md).

#### On your own machine: only to reproduce a failure

CI's Flake gate runs on the pull request; run it locally only to reproduce a
failure CI reported, for that test alone. Outside CI (no `GITHUB_ACTIONS` or
`CI` set to `true`) `./scripts/flake-gate.sh` refuses a run that names no
test, and prints the one supported use (B575am: agents ran the whole
selection on their own machines every round, on top of CI's gate, about 51
minutes a time):

```sh
./scripts/flake-gate.sh --test <target> <test>
```

`<target>` is the integration target the failure names (the second word of
`<package> <target>`), or the package of a unit test; `<test>` is the test's
name as the failure prints it (a module path picks one where the function's
name alone would pick several). It runs that test, ignoring the diff, at the
full 20 runs in two lanes beside the rest of its target as CI's gate did, and
builds what it needs; an integration test needs Postgres and Redis
(`DATABASE_URL`, `REDIS_URL`). A failure CI's gate reports prints this
command for each failing test. `--select-only` prints what CI's gate selects
for the change, which is what `./scripts/pre-commit-check.sh --full` runs.

#### The time budget of a pull request

On a pull request the gate is never the job CI waits on last. Before its
runs it estimates the selection's test time from
`.config/ci-test-weights.txt`: a target's seconds are its two CI passes,
which is what one run of the gate's two lanes does; a process pair that runs
some of a target's tests is charged its start in full (`START_SECONDS`,
1.2 s) and three times their share of the rest of the weight, at most all
of it (`PARALLEL_SHARE`: a target's weight is its time with four tests at
once, and a test run alone has none to overlap with; both fitted on
B575am's own runs), plus `@per_target`; a
target the file does not list, and a unit test binary, is charged
`@default` (10 s). The budget is what the slowest Test shard of the same CI
run is planned to take: the most of the `planned load, shard N` lines that
`scripts/ci-test-shard.sh` prints for that run's shard count (the partition
every shard computes from the same weights; the per shard budget in
`.config/ci-budgets.txt` is a ceiling a fifth or more above it, and would
let the gate run past the shards), less the time since the run's tests were ready
(when Build tests' artifact was made, which is when the shards start too, so
a gate that started late does not get the shards' time again). When the budget cannot be derived, the
fallback `BUDGET_FALLBACK` in `crates/ci-tools/src/flake_gate/mod.rs`
(600 s) applies and the gate says why; `FLAKE_GATE_BUDGET=<seconds>`
overrides either.

With a budget the gate waits for the prebuilt binaries the tests the pull
request adds or changes need, and for the unit tests whenever any selected
test is one (the Unit tests job ends before Build tests does). A target
selected only through a changed helper whose binary comes later
(`cluster_test`; the Pagefind harness) would
spend the budget waiting, so it is left to the daily run and the gate
says so.

"Adds or changes" means the test's own lines changed. A test named only
because a helper it calls changed is selected through a helper, as a whole
target selected through a fixture is. In each run the targets holding a
test the pull request changes run first, so a failure elsewhere, which ends
the gate, cannot keep them from running.

A selection whose estimate fits runs as above. One that does not is planned
in this order, never past the budget:

1. every test the pull request adds or changes, 20 times if all fit, else as
   many runs as fit, and at least once (if even one run of them is over the
   budget they run once anyway, with a warning: a changed test always runs);
2. of the tests selected only through a changed helper or fixture, in an
   order drawn from the base seed, up to 40 that fit at 20 runs;
3. the rest of them, in the same order, each that still fits at 5 runs.

Anything left does not run on the pull request. The daily run (below) runs
it when its slice comes round, if it is in the full selection: every test
reached through the shared fixture, and the shared crates' own unit tests.
A unit test selected only through a test helper of its own crate is not,
and a pull request's budget may leave it out. The gate prints the base seed, the estimate at the rules above, the
budget and how it was derived, and each group's tests, so
`FLAKE_GATE_SEED=<seed> FLAKE_GATE_BUDGET=<budget> ./scripts/flake-gate.sh
--time-budget` repeats the plan. The budget chooses what runs; it is not a
timeout, and the job's `timeout-minutes` only catches a hang.

#### The daily run, and checking `main` by hand

Every day at 00:37 UTC (the hour with the fewest CI runs) the workflow runs a
slice of the full selection on `main` (`select=daily`, `flake-gate --daily`),
from the prebuilt binaries of `main`'s push CI run of its head. When there
are none to take (`main` unchanged for more than the artifact's day, or a
Markdown-only head with no CI run), it builds them first, as Build tests
does, about 15 minutes. The full
selection is what a change to every line of the shared fixture would select
(`--all`). At 20 runs it is about 25 hours of tests (run 50774764288: 65 to
75 minutes a run), more than a hosted job's six, so the gate cuts it into
seven slices (`DAILY_DAYS`) of at most four hours of estimated test time
each (`DAILY_BUDGET`, the same estimate as a pull request's budget). If a
slice would pass four hours there are more slices, with a warning. The
slices follow a fixed order (target, then test; a target that runs whole
beside its tests stays in one slice): the fewest contiguous slices that each
fit four hours, at least seven, made as even as that count allows, so a
slice passes four hours only when the suite as a whole no longer fits. The day
number (days since 1970-01-01, UTC) picks the slice (day mod slices) and
seeds the shuffles, and the log prints the date, that seed, each slice's
estimate, how many days a full pass takes and today's tests. Every test of
the slice runs 20 times, so while the suite stays as it is every test of
the full selection runs 20 times once in seven days. The slices are cut
again from each day's suite and weights, not tracked from day to day, so a
test the suite's changes move across a cut can be missed once, or run
twice, in a pass, and a selection past seven times four hours takes more
days (the warning says how many). A slice that one target alone takes
past four hours holds just that much, and says so. To repeat a day:
`gh workflow run flake-gate.yml --ref main -f select=daily -f
day=YYYY-MM-DD`.

When it fails, its *Flake issues* job (the only job of the workflow that may
write issues) opens an issue labelled `flake` for each failing test, naming
the test, its target, the lane, the seed, the command that reproduces it and
the run. If an open `flake` issue is already about that test of that target
(by its title, or the `test:` and `target:` lines of its body), it comments
there instead. It reads only the gate's own lines: what a failing process
printed, copied into the log after a head that counts its lines, is skipped. A run that fails before any test does gets one issue saying so. It
never pushes or changes code, and a run that passes opens and closes
nothing. Close the issue with the fix.

By hand, `gh workflow run flake-gate.yml --ref main -f select=all` runs the
whole full selection with no budget (a sample of 40 at 20 runs, the rest at
5), which takes longer than the job's six hours and is for its first runs. A
dispatched run has no time budget unless `-f budget=auto` (as a pull request)
or `-f budget=<seconds>` sets one (with `select=daily`, it replaces the four
hours), and opens issues only with `-f
issues=true`. A pull request's gate ignores these inputs.

## The budgets

A time has two lines (B575ch): over its **limit** is a warning, and over its
**blocking line** a failure. So a pull request is red for time when its own
tests are more than 10% over a limit, or when tests became far slower, and never
because a passing test it did not touch landed a little over a line.

| What | Limit: over it warns | Over this it blocks | Where |
| --- | --- | --- | --- |
| One test | 30 s, else on the allowlist with its time and reason | 60 s (`test_block 2`); in its slower pass alone 90 s | `scripts/ci-slow-tests.sh`, `.config/slow-tests.txt` |
| An allowlisted test | twice its recorded time | twice that | the same |
| One target's test time, twice its faster pass, calibrated | 150 s, else twice its `@target` line, with its time and reason | 300 s, or twice that (`target_block 2`) | `scripts/ci-time-budgets.sh`, `.config/ci-budgets.txt` (see "Keeping tests short") |
| **A test or a target whose file the change adds or changes** | the same limit | **10% over the limit** (`own_tolerance 10`) | `scripts/ci-time-limits.sh` |
| A shard's integration passes | 1100 s, its targets calibrated, set on four shards and kept on six since B619a | 1500 s of wall time, as measured (`shard_wall`) | `scripts/ci-time-budgets.sh`, `.config/ci-budgets.txt` |
| The suite's tests, each target divided by its calibration | 5% over the last `suite` baseline | 6919 s (`suite_cap`), whatever the baseline | the same |
| A target's weight in the partition | a factor of 2 either way (`drift 2`) | never | the same, `.config/ci-test-weights.txt` |

**The 10% rule.** A pull request at most 10% over a time limit merges, its own
tests included, and a follow-up pull request makes the tests faster. The warning
says that one is owed. The 10% is measured from the limit, never from an earlier
overrun, so one overrun makes no room for the next. A test is the change's own
when the change adds or changes its source file: `tests/<target>.rs` or anything
in `tests/<target>/` for an integration target, the file of its innermost module
for a unit test, any file of the crate for its doc tests. That is read from the
diff against the merge base (`scripts/ci-changed-files.sh`), only once something
is over its limit, and a diff that cannot be read makes every test the change's
own.

The rule is the same on a pull request, on a push to `main` and on a dispatched
run, in the Test shards, the Unit tests, the Doc tests and the Cluster job. On
`main` the diff against the merge base is empty, so no test is anybody's own
there. Each warning names the test or target, its time and its limit, and is
listed in the job summary. A report that is missing, empty or malformed, and a
malformed budget or allowlist line, still fail.

What a job may take:

| Job | Budget | Where |
| --- | --- | --- |
| A Test shard | 109 minutes: 79 to wait for Build tests (its own step cancel: Build tests' 60 and 19 of queueing), then 30 for setup, unpacking and the passes, expected 20 (B219, below) | `timeout-minutes` on the Test job and its *Wait for Build tests* step |
| A Coverage shard | 40 minutes: expected 26, plus half | `timeout-minutes` on the Coverage job |
| Build tests | 60 minutes, to catch a hang only: the slowest slot claim seen (14) and the slowest cold job seen (24) fit with room to spare. Expected 8, 14 with a cold cache, 11 to 14 on the self hosted runner when it shares its machine | `timeout-minutes` on the Build tests job |
| The claim of a build slot | 5 minutes, expected under half a minute: over it a warning, never a failure | `WARN_OVER_SECONDS` in Build tests' *Claim a cache slot* step |
| The integration build | 12 minutes, expected 9 to 11 on a shared machine: over it a warning, never a failure | `WARN_OVER_SECONDS` in Build tests' *Build the integration tests* step, `scripts/ci-slow-build.sh` |
| The Flake gate's wait for Build tests | 89 minutes: a Test shard's 79, and 10 for the CI run to appear | `timeout-minutes` on its *Wait for Build tests of the CI run* step in `flake-gate.yml` |
| Cluster image | 40 minutes: expected up to 30 (a change to a dependency; under 20 when none changed) | `timeout-minutes` on the Cluster image job |
| Cluster | 40 minutes: expected under 10 | `timeout-minutes` on the Cluster job |

A job that waits for Build tests must not give up before Build tests is
cancelled, or a slow build fails every shard. So the waits are derived from the
Build tests limit, and move with it: `scripts/ci-scripts-test.sh` fails when a
step that runs `scripts/ci-wait-prebuilt.sh` has less than that limit and 19
minutes of queueing (and 10 more where it first looks for the CI run), or its
job less than 30 minutes after the wait. The 19 minutes cover the longest queue
seen (18.5), not any queue: when Build tests starts later than that after a
shard, and then takes close to its whole limit, the shard gives up first. Until B691 the limit was 21 minutes,
the usual time plus half. On 2027-01-01 and 02 it cancelled four builds that
were only slow: two had waited 14 minutes for a slot (runs 53204063944 and
53204109548), and two built for 17 (runs 53217374000 and 53221503129).

nextest marks a unit test SLOW in the log after 10 s (`slow-timeout` in the
`ci` profile, `.config/nextest.toml`). The 30 s limit is the gate's, and it
applies to each test:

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

The budget step of each shard passes every report that shard should have, and
fails on one that is missing or empty. `scripts/ci-scripts-test.sh` tests the
parser (`scripts/ci-test-timings.awk`), the guard and the shard script's target
checks against made-up output; it runs first in the Unit tests job and in
`scripts/pre-commit-check.sh`.

### Where a Test shard's minutes go

Measured 2026-12-01, 2026-12-07 (B488) and 2026-12-11 (B219) from the job step times and the `test-timings-shard-N`
artifacts, in seconds. *Setup* is the runner, the containers, the toolchain,
the cache restore, the WASM plugins, Node, Pagefind and MinIO. *Unit* is the
shard's unit or doc step (shard 4: the wait for disk space). *Build* is the
first integration pass less its tests' own time: compiling and linking the
shard's test binaries, and on shard 4 the kernel library too.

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
| 47877529952, `main` before B488 | 1 | 110 | 310 | 349 | 285 | 286 | 22.3 min |
| | 2 | 102 | 353 | 380 | 354 | 337 | 25.4 min |
| | 3 | 112 | 237 | 364 | 422 | 405 | 25.7 min |
| | 4 | 107 | 16 | 568 | 358 | 350 | 23.3 min |
| 47890022149, B488's bundle | 1 | 126 | 358 | 53 | 356 | 356 | 20.8 min |
| | 2 | 119 | 189 | 48 | 291 | 290 | 15.6 min |
| | 3 | 132 | 226 | 85 | 354 | 352 | 19.1 min |
| | 4 | 111 | 68 | 205 | 279 | 279 | 15.7 min |
| 48740628642, B219's four shards (*Unit*: the wait for Build tests; *Build*: download, unpacking and the pass's setup) | 1 | 60 | 358 | 42 | 351 | 353 | 19.3 min |
| | 2 | 60 | 411 | 37 | 492 | 485 | 24.6 min |
| | 3 | 60 | 403 | 112 | 432 | 414 | 23.8 min |
| | 4 | 60 | 372 | 32 | 361 | 367 | 19.6 min |

B219 tried three counts, one run each, on a busy account (other runs' jobs
queued beside these), and kept four, the lowest pull request wall clock:

| Shards | Run | Wall | The run ended on | Test shards' end, from Build tests' start | Own work per shard, normalized |
| --- | --- | --- | --- | --- | --- |
| 6 | 48730882859 | 35.6 min | Cluster (queued 9 minutes, then a cold image build) | 20.7 min | 512 to 659 s |
| 5 | 48736319093 | 30.2 min | a Coverage shard | 24.4 min | 674 to 781 s |
| 4 | 48740628642 | 26.2 min | a Coverage shard | 24.8 min | 805 to 919 s |

More shards shorten the Test job, but not the pull request: from four shards
up the Test shards end within a minute or two of Coverage's slowest shard and
Cluster, and each extra shard is one more job in the runner queue. To
measure a count again, change the Test job's matrix and the Coverage job's
(the two lists must match; `scripts/ci-scripts-test.sh` checks it) on a
branch, push, and compare the runs' wall clocks and each shard's *Shard
time budget* line.
A new count changes each shard's share of the targets, so set the `shard`
budget again from that count's runs (.config/ci-budgets.txt says how it
was set); the `@per_target` weight is per target and holds at any count.

B619a (2026-12-18) went to six. The suite had grown about a quarter since
B219, and the busiest of four shards logged 1054 to 1085 s against the
1100 s `shard` budget on eight green `main` runs (the *Shard time budget*
lines of 49927087467 to 50195777736), so pull requests went red on the
budget with every test green; the Test shards had also become the end of
the run (27 to 31 minutes on pull requests, Coverage ending three to eight
minutes before them). Replayed on those runs with the refreshed weights,
the busiest of five shards measures 830 to 875 s, 24.5% to 20.5% under the
budget, and of six 687 to 740 s, at least a third under it. Five was not
taken: a replay is not a measurement, and the suite's total moves about
3% from run to run (4101 to 4217 s over those runs), about 25 s on a fifth
of it, five times the 5 s by which the worst replay cleared a fifth of
headroom. The Coverage job moved with the Test job, so it does not become
the end of the run instead. The measurement is in `.config/ci-budgets.txt`,
above `shard`.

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
selected packages with `-p`, which resolves other features (an earlier package turned
on clap's `env`); `scripts/ci-test-shard.sh` now passes `--workspace`. And
`@shard4` was 0 though shard 4 builds the kernel library and waits for the
disk before its first test, so it was planned three minutes of tests too
many. `field_index_test`, the slowest target, now copies one seeded template
database per test instead of seeding twelve, which took it from 146 to 174 s
to 71 s over both passes.

B488 found building had grown again, to 350 to 570 s of each first pass on
2026-12-07: 54 more targets at 3.2 s of building each, and the `trovato`
binary compiling the whole kernel a second time (and shard 2's `--bins` step
a third, to run the library's unit tests again). The binary now links the
library, and each shard's kernel targets build as one bundle (above); the
first passes' building went to 48 to 205 s. Shard 1's unit step is the
`--lib` unit tests, waiting for the kernel library, and is now the longest
pre-test step; it is outside the shard budget.

Runner speed alone moves a shard by two minutes or so: run 46754833195's
tests took a fifth longer than 46748047179's on the same commit's partition.
A shard that restores no cache (8 of 25 shard starts in the runs above, most
of them before B371 stopped pull requests saving caches) spends another four
to six minutes building dependencies. B219 took both the building and the
unit and doc steps off the shards (backlog key `ci-split-unit-doc-job` was
the second): Build tests, Unit tests and Doc tests run beside them, and a
cold cache now costs Build tests its minutes, not every shard.

## Keeping tests short

The 30 s line shows one slow test. It did not stop the growth B396 undid:
no test crossed it, and the time came from many tests under it, from
building a binary per new test file, and from weights that no longer matched
the targets. The only signal was the 30 minute cancel, after the cause had
merged. Four more gates now read the timings each shard records, never a
job's wall clock, so a set of artifacts always gets the same answer. Their
numbers live in one file, `.config/ci-budgets.txt`, with the runs they were
measured on. `scripts/ci-time-budgets.sh` reads it for the gates,
`scripts/ci-check-budget-raises.sh` compares it with the base's, and the growth
issues take the suite's baseline and cap from it.

| Gate | Where it runs | Limit | Over it when |
| --- | --- | --- | --- |
| Target | each Test shard, step *Target time budget* | `target 150` | a target's tests, their own times in its faster pass, doubled and divided by its calibration, come to more than 150 s, or more than twice its `@target` line in `.config/slow-tests.txt`; or its slower pass alone does |
| Shard | each Test shard, step *Shard time budget* | `shard 1100` | the shard's two integration passes, building and linking included as measured and each target divided by its calibration, take more than its budget; more than `shard_wall` seconds of wall time blocks; it prints the shard's ten most expensive targets |
| Weights drift | *Test time budgets* job, after the Test shards | `drift 2` | a target, twice its faster pass divided by its calibration (below), measures more than twice, or less than half, its weight in `.config/ci-test-weights.txt` (and more than `@default` seconds away from it). Unlisted targets only produce notices |
| Suite ratchet | *Test time budgets* job | the last `suite` line, plus `suite_tolerance 5` percent | every Test shard's targets, both passes, each divided by its calibration, add up to more than 5% over the baseline |

Over a limit warns; "The budgets" above has the lines that block. The drift gate
never does: it says that the partition is stale, which the daily refresh puts
right.

How each one measures:

- **Target** sums each test's own time (`pass-N.tests`, libtest's
  `--report-time`) over both passes. That counts a test added to a target
  even when it runs beside the others: three 20 s tests added to
  `timer_test` (B425's throwaway run 46920724243) took it from about 98 to
  217 s of test time, and failed, though its wall time went only from about
  27 to 56 s. Four tests run at once and a test is charged its lock waits, so
  test time is larger than wall time (`field_index_test`: 435 s of test time
  in 126 s), and the budget is set from it, 150 s. One limit: in a target
  whose tests already queue on one lock, a new test that does not take the
  lock mostly replaces waiting (the same three tests in `cron_scheduler_test`
  added 24 s of test time and 10 s of wall time), which is also about all it
  costs the shard. What the shard pays in wall time is the shard gate's.
- **Shard** adds `pass-1.time` and `pass-2.time`, which
  `scripts/ci-test-shard.sh` writes (`PASS_TIME_FILE`): since B219 each
  pass runs the shard's targets from Build tests' binaries, building
  nothing (until then the first pass built and linked the shard's test
  binaries, and shard 4's the kernel library too, which had a budget of its
  own, `shard4`). Setup and the wait for Build tests are left out; they
  vary with the runner and the queue, not with the tests. `cache-hit.txt`
  says whether the passes ran on an exact rust-cache (`true` or `false`;
  anything else fails), and a shard over `shard_wall` without one is reported,
  not failed: the dependency build used to be in the first pass. Since B219
  the passes compile nothing, whatever Build tests restored, so the Test
  job always writes `true` and that overrun always fails.
- **Weights drift** and **Suite ratchet** need every shard, so they run in
  the *Test time budgets* job, which downloads every `test-timings-shard-N`
  artifacts after the Test shards; the two gates run when every shard
  passed. The job summary shows each shard against its budget,
  its runner index and its normalized test time, and the suite against its
  baseline, also when a shard failed its own budget, and lists what is over a
  limit without blocking.
- **Suite ratchet** measures the code, not the runner. GitHub's runners come
  in two kinds about 30% apart, so the four shards' wall time moved by about
  15% between runs of the same code, three times the 5% tolerance: the gate
  failed B380a, B419b and BG4f for the runner they drew, and the baseline was
  raised over noise twice. Since B488 it adds up each shard's
  targets' time over both passes (`pass-N.txt`), divided by the shard's
  **runner index**: the median, over the shard's targets weighted at
  `index_min` (5) seconds or more in `.config/ci-test-weights.txt`, of
  measured time over weight. A slow runner runs every target slower and its
  index rises with it; a pull request that adds a target, or slows one, does
  not move the median of some forty. Replayed on every `main` run from
  2026-12-02 to 07, the normalized total was a median 1.0% (at most 4.2%)
  from the median of the seven runs around it, the wall total 3.0% (at most
  14.1%). Building is left to the shard budgets, which count wall
  time, and so is a cold cache, which changes the build and not the tests.
  Two limits: a change that slows every test by the same factor (the shared
  fixture, say) reads as a slow runner, and only the shard budgets, which
  count wall time, can see it, once it takes a shard over its budget; and a
  target bound by sleeps
  and timeouts does not speed up on a fast runner, so on one its normalized
  time reads high; that is most of the noise left.
  The weights drift gate divides by the same index, so a target is held to
  its weight on the weights' scale: before B488, seven of the eight pull
  request runs that failed *Test time budgets* with every test green (B274,
  B318, B468) failed drift, on targets whose weights were stale or whose
  runner was slow. [The measurement](design/ci-time-2026-12.md) has the
  runs, the replay and why the time grew.

### Writing a test that costs little

Almost every test that made the suite slow was written with care and passed its
30 s line. What it cost came from its setup, not from what it checks. In the
order to ask:

1. **Does it need an app?** A rule that can be tested as a function belongs in a
   unit test, which starts nothing.
2. **Use the shared app.** `common::shared_app()` inside `common::run_test`. An
   app of a test's own (`TestApp::new`, `with_config`, `for_site`) is a second
   start; build one only for a setting that is read at start, and then one for
   all the tests of the file that need the same setting.
3. **Join a group.** A small target that meets the rules of
   [Groups of small targets](#groups-of-small-targets) gets a line in
   `.config/ci-test-groups.txt` in the pull request that adds it. Alone, most of
   its time is the start of its app.
4. **A database of your own is a copy, not a migration.**
   `common::migrated_db::migrated_scratch_db("label")` copies a migrated
   template that exists once per server; `ScratchDb::create` followed by
   `run_migrations` applies every migration again. A test of one migration takes
   `scratch_db_migrated_before("label", "name_of_the_migration")`, which copies
   the database as it was just before it. Run the migrations by hand only when
   running them is what the test checks.
5. **Seed as few rows as still prove it, and seed them once.** Where a plan or
   a limit needs many rows, find the number where the test starts to fail for
   the wrong reason and stay a few times above it. When several tests need the
   same rows, or indexes built over them, put them in one template and copy it
   (`Fixture` in `field_index_test.rs`).
6. **Wait for a fact, not for a time.** Ask whether the thing has happened
   instead of sleeping until it must have. `common::settle_cache_generations()`
   sleeps 750 ms each time, because it waits for other servers; a test that only
   reads through its own app usually needs no wait, since a write clears the
   cache of its own server before it returns.
7. **Send independent requests side by side.** Hundreds of requests, commands or
   timeouts that do not depend on each other need not queue. Keep in order what
   has an order, and assert that every one of them was sent.

Before a test is made cheaper, break the code it guards and see it fail, then do
the same with the cheaper version. A test that got faster because it no longer
looks is the one thing worse than a slow one.

What made the most expensive targets slow, when B686 went through them:

| Target | What its time went on | What it does now |
| --- | --- | --- |
| `group_conversation_plan_test` | A seed of 100,000 conversations, for two query plans | 20,000 conversations, where both plans still turn to a sequential scan without their indexes |
| `permission_route_walk_test` | Every write route asked one after another, and 750 ms of sleep around each grant | Four requests at a time, and it asks whether the grant is in force |
| `performance_test` | 750 ms of sleep before each measured page, and cleanups that changed the site under its neighbours | The fixture waits for the watcher's next two looks, with the watcher looking more often, and a cleanup takes the site to itself |
| `field_index_test` | Every test built the same indexes over the same 12,000 items | Templates with the indexes built, and 1,200 items where no plan is read |
| `site_audit_test` | Fourteen runs of the `trovato` program, one after another, each ending with a wait of a second | The next starts once the one before has recorded its change, and so during that wait |
| `redis_stuck_test` | Real five second timeouts, waited out one test at a time | The same timeouts, waited out together |
| `tag_move_test`, `tile_move_test`, `comment_move_test`, `menu_move_test` and about forty more | Every migration applied to an empty database, for each test | A copy of a template |

### What the gates measure since B575a, and why it is stable

On an unchanged commit every gate gives the same verdict on any GitHub
runner. Until B575a about four in ten CI runs were red and most of those
were these gates judging the runner: in 10 of 18 failed runs of 2026-12-09
and 10 a time gate was the only failure, and four went green on a rerun of
the same commit. [The measurement](design/ci-flakes-2026-12/gate-inputs.md)
rebuilt every gate's input from the job logs of 372 attempts and replayed
the old and new gates on them. Two statistics do the work, both in
`measure` in `scripts/ci-time-budgets.sh`:

- **A calibration for each target.** Each target's seconds are divided by
  `1 - scale + scale * index`. The *index* is the shard's runner index, now
  the median over the targets weighted at `index_min` seconds or more that
  carry no scale. A target's *scale*, the third column of its line in
  `.config/ci-test-weights.txt` (1 when there is none), is the part of its
  time that moves with the runner. `performance_test`, `redis_stuck_test`
  and others wait on their own sleeps and timeouts, take as long on a fast
  runner as on a slow one, and divided by the whole index they read up to
  half again too high on the fast kind. That was most of what still split
  the suite gate. `scripts/ci-time-budgets.sh fit <timings dir>...` fits
  the scales from many shards' timings (the line through each target's time
  over weight against its runner index); only targets under 0.8 carry one.
- **The faster of the two passes.** Both passes run the same tests on the
  same runner minutes apart, so a neighbour, a lock wait or a one off stall
  slows one of them; the faster is what the code costs. A test slow in both
  passes is slow in this too.

Per gate:

| Gate | Measures | Was moved by | Replayed: commits split, old then new |
| --- | --- | --- | --- |
| Suite | both passes of each target, divided by its calibration, added up | the runner kind, through targets bound by sleeps | 28 of 66, then 0 |
| Shard | building and setup as measured, plus both passes of each target divided by its calibration | the runner kind (a slow runner took the same shard a fifth longer) | 27 of 284, then 16, all from before B488's bundle, when shards sat at their budgets with 350 to 650 s of building |
| Weights drift | twice the faster pass, divided by the calibration | one slow pass of a small target (`mail_queue_test` 20.2 s against 9.7) | 15 of 66, then 1 |
| Target | the tests' own times in the faster pass, doubled, divided by the calibration | a one off wait in one pass (`zz_operator_cli_test`, four tests at 61 to 75 s) | 3 of 284, then 1 (that test stalled in both passes) |
| Slow test | an integration test's faster pass, divided by its target's calibration; unit and doc tests as before | the same | 1 of 284, then 0 |

Why building is not divided: it took the same on both kinds of runner (356
and 350 s on indexes 0.75 and 1.11, run 47707548921), so dividing it by an
index measured on the tests would add noise; a cold cache is still reported,
not failed. The numbers in `.config/ci-budgets.txt` are unchanged, except
the suite baseline: the measurement changed, so it was re-measured on the
run the previous line came from (3291 s then, 3133 s on the new measure),
with the same 5% tolerance.

Each gate still sees what it should. `scripts/ci-time-budgets-test.sh`
runs the gates on four pairs of attempts CI recorded (the fixtures in
`scripts/ci-time-budgets-test/`) and checks that each pair, which the old
gate split, now gets one verdict, and that a tenth added to the suite (as
new targets, or as its slowest targets slowed), six minutes of new tests in one
shard, a target more than doubled and a test grown past 30 s in both passes
all warn, and that a third added to the suite, or the last two in a file the
change touches, fail. It runs in the Test job's first shard and in
`scripts/pre-commit-check.sh`, in under ten seconds.

The faster pass and the calibration each hide something, so each has a
backstop that reads the raw seconds:

- a test off the allowlist whose slower pass alone takes more than three times
  its budget (90 s) fails the slow test gate, whoever changed it, so a
  test that is slow only on a used database is still caught;
- a target's slower pass alone is held to the limit, and the blocking line, of
  both passes;
- a shard whose two passes take more than `shard_wall` (1500 s) of wall time
  fails the shard gate, whatever the runner index says, so a slowdown of
  every test by one factor, which the index reads as a slow runner, still
  fails once it costs a quarter more than a shard's budget; no shard
  with an exact cache took more than 1445 s in the 372 attempts measured;
- a scale must be under 0.8 (the fit writes none higher), so a weights line
  cannot take a target out of the index by claiming it moves with the runner.

What is left: a uniform slowdown under that wall ceiling still reads as a
slow runner; and targets whose time is their own timers (`redis_stuck_test`,
whose two passes come to 120, 130, 150 or 180 s) or that stall
(`zz_operator_cli_test`) are fixed in the tests themselves (B575b), since
the harness cannot time a test's own sleeps.

A shard that ran one pass is measured by the same statistics, over a second
pass made from the first ([One pass](#one-pass)).

Every report a gate reads must exist and hold numbers: a missing or empty
one, a line that is not `<target> [<test>] <seconds>`, a cache result that
is neither `true` nor `false`, a budget that is not a number, or an
`@target` line without a reason fails the gate. `scripts/ci-scripts-test.sh` tests each gate under and
over its budget against made up timings.

### Fixing a red gate

Each message names the test or target, its time and its limit. A red one is over
its blocking line ("The budgets", above). There are three ways out, and a reviewer
sees which one was taken:

1. **Make the test faster.** The shard gate's table and the target gate's
   list say where the time went. This is the fix to try first, and the only one
   for the suite's cap: join tests with older ones, share setup and remove
   duplicates, as long as every behaviour that was checked is still checked, and
   list in the pull request each test removed or merged with the one that now
   covers it.
2. **Check the nightly refresh.** Feature pull requests never edit
   `.config/ci-test-weights.txt`. Investigate listed drift and check the
   refresh pull request for stale weights.
3. **Record why a target or a test takes longer**, with a reason a reviewer
   reads: an `@target <package>::<target> | <seconds> | <reason>` line in
   `.config/slow-tests.txt`, or a test's own line there. Its limit is then twice
   that time.

**No pull request raises a number in `.config/ci-budgets.txt` to get itself
merged.** The suite's baseline rose from 3133 to 5535 s in 19 days, a line at a
time, because the pull request it stopped could raise it, so it held nothing
back. `scripts/ci-check-budget-raises.sh` (the Format job) compares each name's
last line with the merge base and fails when the baseline, the cap or a limit is
higher, unless the new line says `approved by the owner <YYYY-MM-DD>`. That is
the owner's to say. An agent never writes that phrase on its own: over the cap it
makes tests faster, or stops and asks. Lowering a number is free, and a pull
request that made the suite faster may add a lower `suite` line. A `shard` budget
moves only with the Test job's `timeout-minutes` and the tables above.

### Lasting growth opens an issue

A warning on one pull request is nobody's, so growth that lasts is reported.
After the daily weights refresh, the *Lasting growth issues* job of
`.github/workflows/refresh-weights.yml` takes the same timings of up to eight
recent green `main` runs, and from them the median of each target, of each
integration test and of the suite, measured as the gates measure them
(`scripts/ci-time-budgets.sh values`). For each median over its limit, not its
blocking line, it opens one issue labelled `ci-time` with the name, the median,
the limit, the runs and the median before the slowdown. The suite's issue opens
from 5% over the baseline, and lists the ten targets that grew most since the
baseline's date and the days left to the cap at the pace of the last two weeks.

- One slow run opens nothing, and with fewer than three usable runs nothing opens
  and the job summary says so.
- An open issue of the same title gets a comment only when the median has risen
  by a tenth or more since it last gave one, in its text or in a comment of the
  workflow's own; what anyone else writes there changes nothing. Nothing closes an
  issue but a person.
- What a time was before the slowdown is read from one older green run a day, as
  far back as the artifacts are kept (30 days), fetched only when something is
  over: the times are split in two where that leaves each part closest to its own
  mean, and the median before the split is given when the later one is 5% higher.
- **The fix brings the time back to that earlier median or lower, not just under
  the limit**, by the first way of "Fixing a red gate".

`scripts/ci-time-issues.sh <samples> --dry-run` prints what it would do. The
rules are in `crates/ci-tools/src/time_issues.rs`, on the code that opens the
`flake` issues.

### A checkout that stalls

From 2026-12-28 to 29 `actions/checkout` took 20 to 40 minutes in five runs: its
`git fetch` of one commit got no more data from GitHub, and git waits for ever
by default. Every workflow that checks out sets `GIT_HTTP_LOW_SPEED_LIMIT` (1000
bytes a second) and `GIT_HTTP_LOW_SPEED_TIME` (60 s), so git gives such a
transfer up after a minute. The action passes its environment to git and tries a
failed fetch three times, 10 to 20 s apart. A called workflow does not inherit
its caller's `env`, so each has its own copy, which
`scripts/ci-scripts-test.sh` checks.

The first baselines (2026-12-02), from the warm runs after B396 listed in the
budgets file: the target with the most test time off the allowlist measured
130.4 s (`redis_stuck_test`, steady at 120 to 130 s); shards took
566 to 997 s (shard 4, 717 to 1090 s); the suite 2817 to 3679 s, so the baseline is 3700 s, the
slowest run rounded up, since runner speed alone moves the total by about
ten percent. Against the B396 "before" runs 46713247133 and 46720291922 the
shard gate fails shard 4 (1469 and 1392 s). B488 changed the suite line to
normalized test time; its first baseline is in `.config/ci-budgets.txt`.

## Remeasuring

Daily or on manual dispatch from `main`, the weights workflow feeds eight
recent successful main runs to `scripts/ci-refresh-weights.sh` and updates
one pull request from `ci/refresh-weights`. It skips runs missing shard
timings and dispatches CI and the Flake gate on the published branch.
If publication fails, download
the artifact and review the diff in the job summary.

Each shard uploads its timings as the `test-timings-shard-N` artifact: one
line per integration target per pass (`pass-N.txt`), one per integration test
(`pass-N.tests`), each pass's seconds (`pass-N.time`), `passes.txt` (1 or 2, see
[One pass](#one-pass); with 1, `again.list` and the times of what ran again), and
`cache-hit.txt` (always `true` since B219, see "Shard" above). The Unit tests job uploads its two
nextest JUnit reports as `unit-test-timings`, and the Doc tests job its
`doc.txt` as `doc-test-timings`. To
rebalance, take several recent runs' artifacts, divide each target's time
(the sum of its two passes) by its calibration (`1 - scale + scale *
index`, with the runner index the suite gate prints), and set each target's weight to the median of that over the
runs. Dividing by the index keeps the weights on the scale they had, so the
suite baseline stays comparable, and a target is not weighted by the kind of
runner it last landed on. Set the `@shard` lines to what each shard's
integration passes do besides its targets: since B219 a shard builds
nothing, so each is 0 (until then shard 4 built the kernel library and
fixture at the start of its first pass). After a refresh, run `scripts/ci-time-budgets.sh fit` over the same
runs' artifacts (a few dozen shards at least; a target needs eight) and
write the scales it prints as each listed target's third column, then run
it again until it prints the same: a scale takes its target out of the
index, which moves the others a little. Set `@per_target` to what one more
target costs a pass besides its tests: its building, until B219, and since
then only starting its process. Count each fixed cost once, in `@shard` or in `@per_target`, never
both. The partition is longest first onto the least loaded shard, so the
weights only need to be right relative to each other.

The timeouts are budgets for a hang, not for a slow run: if the expected times
move, move them too, to the new expected time plus half, and say so in their
comments. Build tests is the exception: its time varies too much for that, so
its limit holds the slowest job seen, and the waits for it follow. A cold dependency cache (a new toolchain, a change to the dev
profile) adds about six minutes to a Test shard. Caches are saved on `main`
only: the repository has 10 GB of cache storage, and when pull requests saved
their own copies they pushed `main`'s out, so `main`'s next run started cold.
Keep `main`'s caches together under 10 GB (the Actions caches page, or
`gh api repos/{owner}/{repo}/actions/cache/usage`); a job that adds one should
say what it costs.

B488 refreshed them this way, from the six `main` runs after B413 and two of
its own; [the measurement](design/ci-time-2026-12.md) has the script's
numbers.

Locally, with Postgres and Redis up (`docker compose up -d postgres redis`):

```sh
docker compose exec postgres createdb -U trovato trovato_test   # once; the harness migrates it
export DATABASE_URL=postgres://trovato:trovato@localhost:5432/trovato_test
export REDIS_URL=redis://127.0.0.1:6379

# one shard, as CI runs it, with its timings
time SHARD=1 TOTAL_SHARDS=6 TIMINGS_FILE=/tmp/shard1.txt ./scripts/ci-test-shard.sh
./scripts/ci-slow-tests.sh /tmp/shard1.txt

# the unit tests, with the JUnit report the guard reads
cargo nextest run --workspace --lib --bins --profile ci
./scripts/ci-slow-tests.sh target/nextest/ci/junit.xml

# every test that exists, by name: nothing may disappear from these
cargo nextest list --workspace --run-ignored all --message-format oneline
cargo test --all --doc -- --list
```

`REDIS_URL` must not name one of Redis databases 6 to 15 (it is database 0 when
it names none). They are kept for tests that need one to themselves, and most of
those empty it, which would end the suite's sessions part way through a test. The
shared fixture (`TestApp`) refuses to build an app for a suite pointed at one.

That is what CI itself runs. For local work, including by an agent, see "How
to test fast" in `CONTRIBUTING.md`: `scripts/test-changed.sh` while iterating
and `scripts/test-all.sh` for the final run. The measurements behind them are
in `docs/performance/test-suite.md`.

### The flake hunt

A test that fails one run in ten passes most pull requests and reddens the
rest. `scripts/ci-flake-hunt.sh` runs the integration targets many times the
way a Test shard does and counts:

```sh
./scripts/ci-flake-hunt.sh --runs 5                      # every shard, five times
./scripts/ci-flake-hunt.sh --runs 3 --shard 1 --out /tmp/hunt.md
./scripts/ci-flake-hunt.sh --runs 20 --filter mail_queue_test
```

Each run of a shard is `scripts/ci-test-shard.sh` twice on one database,
with the same partition, the same bundle and `RUST_TEST_THREADS=4`. The
database is the hunt's own, `<name>_hunt_<pid>` beside the one
`DATABASE_URL` names: the hunt creates it (and stops if it exists, rather
than drop a database it did not make), drops and creates it again before
every run, and drops it at the end, also when interrupted. Two hunts on one
server never share one. The Redis database `REDIS_URL` names is emptied
before every run (the hunt speaks to Redis itself, so it takes a host name or
IPv4 address and plain credentials). `--filter` runs only
the named targets, in the shards that hold them (the shard script's `ONLY`).
It never stops at a failure. It prints, and with `--out` writes, a table of
every test that failed at least once: in how many of the runs, in which
pass, and the first line of each distinct failure message; a target whose
process died without a result (a stack overflow, a signal) is a row of its
own. Every panic in a test's output counts as a message, in the order they
came: a test that makes a panic on purpose shows that one first and what
failed it after it. The table is written again after every pass, and says how
many have run until all have, so a hunt that is cut short leaves what it
found. The exit code is 1 when any test failed. Locally it needs what a shard
needs (Postgres, Redis, the WASM plugins) and `psql`; a run of shard 1 took
about ten minutes on a Mac Studio.

In CI it is the *Flake hunt* job of `ci.yml`, four shards at once (its own
count, not the Test job's, and each builds its own share; see "Compile
once"): on a
dispatch of the workflow (`gh workflow run ci.yml --ref <branch> -f
runs=5`; `runs=0` skips it) and nightly on `main`. Each shard's table is
its job summary and the `flake-hunt-shard-N` artifact, with every pass's
log. The job may go red; the workflow does not, and it never runs on a pull
request.

So after the four shards of a nightly run the *Flake hunt issues* job reports
what they found, as the daily Flake gate's *Flake issues* job does and with
the same tool (`flake-gate-issues --hunt`, `crates/ci-tools`). It opens an
issue labelled `flake` for each failing test, with its target, the counts, the
run, the first line of up to 20 distinct messages (the first ten and the last
ten of more), and the commands that run the test and its target again; a
process that died without naming a test gets only the target's. If an open `flake` issue is
already about that test of that target, from the hunt or the gate, it comments
there instead. A shard that left no table, stopped before its last pass, or had
a pass that failed with no failing test to show for it gets an issue that says
so, with no command: what is known is in the job's log and in the artifact, if
the job came as far as keeping one. What a shard that stopped had found by then
is reported too. A night with no failure
reports nothing. It is the only job of the hunt that may write issues, it
closes none, and a dispatched hunt opens none. Close the issue with the fix.
To see what it would open for a run:

```sh
gh run download <run id> --pattern 'flake-hunt-shard-*' --dir /tmp/hunt
cargo run -p trovato-ci-tools --bin flake-gate-issues -- --hunt /tmp/hunt --shards 4 \
  --run-url <url of the run> --dry-run
```

`scripts/ci-flake-hunt-test.sh` tests the script itself with
stand-ins for the shard script, the Postgres client and Redis.


## Regenerating page counts

When a page intentionally changes its work, regenerate its expectations.
Never edit the counts by hand. Review the changed cases under
`crates/kernel/tests/fixtures/performance_counts/` and commit them with the code.

```sh
TROVATO_BLESS_COUNTS=1 cargo test -p trovato-kernel --test performance_test -- --test-threads=1
```
