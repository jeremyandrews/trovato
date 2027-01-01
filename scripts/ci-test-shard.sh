#!/usr/bin/env bash
#
# Run one shard's integration test targets, in order, against $DATABASE_URL.
#
# CI calls this twice per shard, against the same database (on `main`, and on a
# pull request that touches the shared fixture or the CI; any other pull request
# runs it once, scripts/ci-test-passes.sh), because the property worth
# enforcing is not "the suite passes" but "the suite passes again". A test
# that leaves a role, a usage row or a fixed-name user behind passes the first
# time and fails the second, and until the second run existed nothing in CI
# could see it.
#
#   SHARD=1 TOTAL_SHARDS=6 ./scripts/ci-test-shard.sh
#
# CARGO_TEST is the command that builds and runs them, `cargo test` unless
# set. The Coverage job runs this script with `cargo test` under the
# environment `cargo llvm-cov show-env` sets, so each of its shards builds
# only its own share of the instrumented tests (scripts/ci-coverage-shard.sh).
# It also sets COVERAGE_OFFSETS=1, which adds the weights file's
# `@coverage_shard` lines to the partition: a Coverage shard that runs unit
# tests as well gets fewer integration targets (B219c). Every target still
# lands in exactly one shard.
#
# Two more modes (B219), for CI's Test job, which compiles once and runs on
# shards that compile nothing:
#
#   PREBUILD=<manifest> ./scripts/ci-test-shard.sh
#       Builds every target a shard could be given, whatever the shard
#       count: the kernel's bundleable targets as ONE bundle,
#       `ci_shard_bundle_all`, and the rest as their own binaries, in one
#       cargo invocation, and writes <manifest>, which names each binary
#       (below, "THE PREBUILT MANIFEST"). Runs nothing; needs no SHARD.
#   PREBUILT=<manifest> SHARD=1 TOTAL_SHARDS=6 ./scripts/ci-test-shard.sh
#       Runs the shard's targets from the binaries <manifest> names, exactly
#       as a shard runs them from its own build (the same partition, one
#       process per target, `--exact` names from the bundle), and builds
#       nothing. A target of the shard that the manifest does not name fails
#       the shard.
#
# Unset, both, the script builds the shard's own binaries and runs them, as
# it always did; a local run needs neither.
#
# Deliberately free of bash-4isms (no mapfile, no associative arrays) so it runs
# on a developer machine, including macOS's bash 3.2. A CI script nobody can
# execute locally is a script that only gets debugged by pushing.
set -euo pipefail

# PASS_TIME_FILE, when set, gets this pass's seconds, from here to the end
# however it ends: in the first pass that is building and linking the shard's
# test binaries plus running them, in the second running them again. The
# shard and suite budgets (scripts/ci-time-budgets.sh) read it. Written on a
# failure too, so the artifact still holds it.
PASS_TIME_FILE="${PASS_TIME_FILE:-}"
# shellcheck disable=SC2034 # read by the trap below
PASS_START=$(date +%s)
# BUNDLE_SRC, once set below, is the generated bundle sources, one a line,
# removed on exit so none is left behind as a target of a local `cargo test`.
# KEEP_BUNDLE=1 leaves them for the caller to remove: the Coverage shard's
# report reads only the binaries of targets cargo metadata names, the bundle
# among them only while its source exists (scripts/ci-coverage-shard.sh).
BUNDLE_SRC=""
finish() {
  if [ -n "$PASS_TIME_FILE" ]; then echo $(( $(date +%s) - PASS_START )) > "$PASS_TIME_FILE"; fi
  [ "${KEEP_BUNDLE:-}" = 1 ] || printf '%s\n' "$BUNDLE_SRC" | while read -r f; do [ -z "$f" ] || rm -f "$f"; done
}
trap finish EXIT

PREBUILD="${PREBUILD:-}"
PREBUILT="${PREBUILT:-}"
if [ -n "$PREBUILD" ] && [ -n "$PREBUILT" ]; then
  echo "::error::PREBUILD builds the binaries and PREBUILT runs them; set one"
  exit 1
fi
if [ -n "$PREBUILD" ]; then
  # Every target, not one shard's: `all` names the bundle and its directory.
  SHARD=all
  TOTAL_SHARDS=1
else
  SHARD="${SHARD:?SHARD must be set}"
  TOTAL_SHARDS="${TOTAL_SHARDS:?TOTAL_SHARDS must be set}"
fi

# The target list is enumerated from `cargo metadata` rather than hard-coded,
# and partitioned over the whole enumerated list (see the partition below).
# That matters:
# with a hard-coded list, adding a test file and forgetting to register it would
# leave it silently unrun and CI green, which is a worse failure than a red
# build. Here every discovered target lands in exactly one shard by
# construction.
#
# The enumeration itself is the one thing that could fail open, so it is
# checked: an empty workspace list, or an empty shard, fails the job.
#
# One target is left out by name: `cluster_test`, which needs the two node
# harness and runs in the `cluster` job; here it would only skip itself. So
# is the kernel's `ci_shard_bundle_<shard>` (or `ci_shard_bundle_all`, the
# PREBUILD bundle), the file this script writes for itself (below), when
# another shard's run in the same checkout has one in place or a run that
# was killed left it behind. The name is the kernel's
# alone: a target of that name in another package would be selected by the
# same `--test` flag, so it is refused.
#
# Every target passes alone on a fresh database (checked 2026-11-24 by running
# each one by itself against a new `createdb`), so which shard a target lands
# in, and which targets share its database, is a scheduling decision and not a
# correctness one. That was not always so: `language_navigation_test` used to
# pass only when an earlier target in the same database had migrated the
# translation plugin, which is why this list once could not be reordered.
METADATA=$(cargo metadata --no-deps --format-version 1)
ALL=$(
  printf '%s\n' "$METADATA" \
    | jq -r '.packages[] | .name as $p
             | .targets[] | select(.kind[] == "test")
             | "\($p) \(.name)"' \
    | grep -v -e ' cluster_test$' \
    | grep -v -E '^trovato-kernel ci_shard_bundle(_[0-9]+|_all(_[0-9]+)?)?$' \
    | sort
)
RESERVED=$(printf '%s\n' "$ALL" | grep -E ' ci_shard_bundle(_[0-9]+|_all(_[0-9]+)?)?$' || true)
if [ -n "$RESERVED" ]; then
  echo "::error::$(printf '%s' "$RESERVED" | tr '\n' ' ')- the target name ci_shard_bundle is taken by the kernel's generated bundle (scripts/ci-test-shard.sh); rename the target"
  exit 1
fi

TOTAL=$(printf '%s\n' "$ALL" | grep -c . || true)
if [ "$TOTAL" -eq 0 ]; then
  echo "::error::enumerated zero integration test targets — refusing to pass vacuously"
  exit 1
fi
echo "Discovered $TOTAL integration test targets across the workspace."

# One cargo invocation runs the shard (below), and `--test <name>` selects that
# name in every package of the workspace. Two packages with a target of the
# same name would therefore both run on a shard that was assigned only one of
# them, and the timings could not tell the two apart. Refused, rather than
# handled, until a second package with a clashing name exists.
DUPES=$(printf '%s\n' "$ALL" | awk '{print $2}' | sort | uniq -d)
if [ -n "$DUPES" ]; then
  echo "::error::integration target names used by more than one package: $(printf '%s ' "$DUPES" | tr '\n' ' ')- rename one; the shard's single cargo invocation cannot select one without the other"
  exit 1
fi

# The partition. Longest first onto the least loaded shard, by the measured
# cost of each target in .config/ci-test-weights.txt, starting from what each
# shard's passes do besides its targets (its `@shard` line; until B219 shard 4's first
# pass also builds the kernel library). It balances the passes alone, which
# is what the shard budgets count; the unit and doc steps before them are not
# counted (B488: when they were, the shard with the shortest step got the
# most pass time and went over its budget). The Coverage job has no such
# budget and runs its unit tests in shards 1 and 2, so there, and only there
# (COVERAGE_OFFSETS=1), a shard also starts from its `@coverage_shard` line. Index modulo three, which this
# replaced, put the three slowest targets and the unit tests on one runner
# and left it ten minutes behind the other two.
#
# Deterministic: ties go to the lower shard, and equal weights to the target
# that sorts first, so every runner computes the same partition. A target the
# weights file does not list gets the `@default` weight, so a new test file is
# still scheduled, just not cleverly until its time is recorded. Every target
# also costs `@per_target` seconds on top, for building it, which the first
# pass pays whatever the target's run time.
ROOT=$(cd "$(dirname "$0")/.." && pwd)
WEIGHTS="${WEIGHTS:-$ROOT/.config/ci-test-weights.txt}"
if [ ! -r "$WEIGHTS" ]; then
  echo "::error::cannot read the target weights file $WEIGHTS"
  exit 1
fi

# `<target> <source>` for every kernel target that can be a module of the
# bundle: an identifier for a name and a `.rs` file for a source.
BUNDLEABLE=$(printf '%s\n' "$METADATA" \
  | jq -r '.packages[] | select(.name == "trovato-kernel") | .targets[]
           | select(.kind[] == "test") | "\(.name) \(.src_path)"' \
  | awk '$1 ~ /^[A-Za-z_][A-Za-z0-9_]*$/ && $2 ~ /\.rs$/ && NF == 2')

# GROUPS OF SMALL TARGETS (B575ci). .config/ci-test-groups.txt names targets
# that run together in one process and share one app; docs/testing-ci.md says
# which may. A group is one unit here: one shard, one bundle, one process. It
# costs the partition its members' weights, which are measured in the group and
# so hold its one app start once, and one `@per_target`. A target the file does
# not name runs as it always did.
#
# GROUP_TARGETS=0 runs each member in a process of its own again, on the same
# shard and from the same bundle, so the two can be timed from one commit.
# TEST_GROUPS is the file (not GROUPS, which is bash's own variable).
TEST_GROUPS="${TEST_GROUPS:-$ROOT/.config/ci-test-groups.txt}"
GROUP_TARGETS="${GROUP_TARGETS:-1}"
case "$GROUP_TARGETS" in 0 | 1) ;; *) echo "::error::GROUP_TARGETS is 1 (groups on) or 0 (off): '$GROUP_TARGETS'"; exit 1 ;; esac
if [ ! -r "$TEST_GROUPS" ]; then
  echo "::error::cannot read the target groups file $TEST_GROUPS"
  exit 1
fi
# GROUPED: `<target> <group>` for every entry, each checked: a name that is no
# target would otherwise be a target silently out of its group.
GROUPED=$(ALL="$ALL" BUNDLEABLE="$BUNDLEABLE" awk '
  BEGIN {
    n = split(ENVIRON["ALL"], r, "\n"); for (i = 1; i <= n; i++) { split(r[i], f, " "); real[f[1] "::" f[2]] = 1 }
    n = split(ENVIRON["BUNDLEABLE"], r, "\n"); for (i = 1; i <= n; i++) { split(r[i], f, " "); fits["trovato-kernel::" f[1]] = 1 }
  }
  function no(why) { printf "::error::%s:%d: %s\n", FILENAME, FNR, why > "/dev/stderr"; bad = 1 }
  { sub(/#.*/, "") }
  !NF { next }
  NF != 2 || $2 !~ /^[A-Za-z0-9_]+$/ { no("an entry is `<package>::<target> <group>`: " $0); next }
  !($1 in real) { no($1 " is no integration target"); next }
  !($1 in fits) { no($1 " is not in the kernel'\''s bundle, so it cannot share a process"); next }
  $1 in seen { no($1 " is named twice"); next }
  { seen[$1] = 1; t = $1; sub(/^.*::/, "", t); print t, $2 }
  END { exit bad }' "$TEST_GROUPS") || exit 1

PLAN=$(printf '%s\n' "$ALL" | GROUPED="$GROUPED" awk -v n="$TOTAL_SHARDS" -v wf="$WEIGHTS" -v cov="${COVERAGE_OFFSETS:-}" '
  BEGIN {
    dflt = 10; per = 0
    while ((getline line < wf) > 0) {
      sub(/#.*/, "", line)
      if (line !~ /[^ \t]/) continue
      k = split(line, f, " ")
      if (f[1] == "@default") dflt = f[2] + 0
      else if (f[1] == "@per_target") per = f[2] + 0
      else if (f[1] ~ /^@shard[0-9]+$/) base[substr(f[1], 7) + 0] = f[2] + 0
      else if (f[1] ~ /^@coverage_shard[0-9]+$/) { if (cov == "1") extra[substr(f[1], 16) + 0] = f[2] + 0 }
      else w[f[1]] = f[2] + 0
    }
    k = split(ENVIRON["GROUPED"], r, "\n")
    for (i = 1; i <= k; i++) if (split(r[i], f, " ") == 2) group["trovato-kernel::" f[1]] = f[2]
  }
  # cost is of a unit: a target, or a group, held by its first member (unit).
  {
    pkg[NR] = $1; tgt[NR] = $2; key = $1 "::" $2; own[NR] = ((key in w) ? w[key] : dflt)
    unit[NR] = NR
    if (key in group) { if (group[key] in first) unit[NR] = first[group[key]]; else first[group[key]] = NR }
    cost[unit[NR]] += own[NR] + (unit[NR] == NR ? per : 0)
  }
  END {
    for (s = 1; s <= n; s++) load[s] = base[s] + extra[s]
    for (i = 1; i <= NR; i++) done[i] = (unit[i] != i)
    for (k = 1; k <= NR; k++) {
      best = 0
      for (i = 1; i <= NR; i++)
        if (!done[i] && (best == 0 || cost[i] > cost[best])) best = i
      if (best == 0) break
      done[best] = 1
      to = 1
      for (s = 2; s <= n; s++) if (load[s] < load[to]) to = s
      load[to] += cost[best]
      shard[best] = to
    }
    for (i = 1; i <= NR; i++) print shard[unit[i]], pkg[i], tgt[i], own[i]
    for (s = 1; s <= n; s++) printf "@load %d %d\n", s, load[s]
  }')

printf '%s\n' "$PLAN" | awk '$1 == "@load" {print "  planned load, shard " $2 ": " $3 " s"}'

if [ -n "$PREBUILD" ]; then
  # Every target the partition places, whichever shard it places it on.
  if [ -n "${ONLY:-}" ] || [ -n "${PLAN_FILE:-}" ]; then
    echo "::error::PREBUILD builds every target; ONLY and PLAN_FILE select a shard's"
    exit 1
  fi
  MINE=$(printf '%s\n' "$PLAN" | awk '$1 ~ /^[0-9]+$/ {print $2, $3}')
else
  MINE=$(printf '%s\n' "$PLAN" | awk -v s="$SHARD" '$1 == s {print $2, $3}')
fi

COUNT=$(printf '%s\n' "$MINE" | grep -c . || true)
if [ "$COUNT" -eq 0 ]; then
  echo "::error::shard $SHARD selected no targets out of $TOTAL"
  exit 1
fi

# ONLY, when set, is a space separated list of target names: the shard runs
# those of its targets and no others, with the partition unchanged, so each
# still shares its database with what came before it in its own shard only
# as far as the list allows. scripts/ci-flake-hunt.sh sets it for --filter, and
# scripts/ci-rerun-over-budget.sh for the targets a shard's only pass left over
# a budget. A list that names none of this shard's targets fails.
if [ -n "${ONLY:-}" ]; then
  MINE=$(printf '%s\n' "$MINE" | ONLY="$ONLY" awk '
    BEGIN { n = split(ENVIRON["ONLY"], o, " "); for (i = 1; i <= n; i++) want[o[i]] = 1 }
    $2 in want')
  COUNT=$(printf '%s\n' "$MINE" | grep -c . || true)
  if [ "$COUNT" -eq 0 ]; then
    echo "::error::shard $SHARD has none of the targets named in ONLY ($ONLY)"
    exit 1
  fi
fi

# PLAN_FILE, when set, gets this shard's `<package> <target>` lines and the
# script stops there: scripts/test-all.sh runs every shard of the partition at
# once on one machine, and asks this script which targets are whose so it does
# not keep a second copy of the partition. CI never sets it.
if [ -n "${PLAN_FILE:-}" ]; then
  printf '%s\n' "$MINE" > "$PLAN_FILE"
  exit 0
fi
echo "shard $SHARD runs $COUNT of $TOTAL target(s):"
printf '%s\n' "$MINE" | sed 's/^/  /'

# Where the time goes, for scripts/ci-slow-tests.sh and the weights file.
# Optional: unset, nothing is written.
#   TIMINGS_FILE       one `<package>::<target> <seconds>` line per target
#   TEST_TIMINGS_FILE  one `<package>::<target> <test> <seconds>` line per test
#   PASS_TIME_FILE     this pass's seconds (see the top of this script)
TIMINGS_FILE="${TIMINGS_FILE:-}"
TEST_TIMINGS_FILE="${TEST_TIMINGS_FILE:-}"

# ONE cargo invocation for the whole shard, every selected target. One per
# package, which this was, built the kernel a second time for `trovato-mcp`'s
# single target, because each `-p` selection resolves the kernel's features on
# its own: two minutes of the shard for one test file (run 45397439767).
#
# `--workspace`, not `-p` for each package with a target here, for the same
# reason: features are resolved over the packages selected, and trovato-mcp
# turns on clap's `env`, which the kernel's own selection does not. The unit
# and doc steps before this build the whole workspace, so a shard without
# trovato-mcp's target compiled trovato-kernel, trovato-sdk and
# trovato-test-utils a second time with other hashes: 95 and 108 s of shards 1
# and 2 in run 46748047179 (B396). With `--workspace` and `--test` filters,
# cargo still builds only the named test binaries and what they need, with the
# features the unit and doc steps used. cargo still runs the targets one after another, so no two
# of them touch the database at the same time; the tests INSIDE a target run
# in parallel (four threads, below), as they do in a local `cargo test`, which
# is what the targets' own locks are written for.
#
# libtest and not nextest, deliberately, for these targets. nextest runs every
# test in its own process, and every process here builds its own TestApp: the
# WASM plugins compiled, the templates parsed, the database checked. Measured
# on front_page_test: its fifteen tests take 3.6 s in one process and 26 s as
# fifteen, 45 CPU-seconds against 3.3. Four cores do not win back a thirteen
# fold increase in work. Unit tests, which build nothing, do run under nextest.
# Four test threads per target, the CPU count of a GitHub-hosted runner,
# whatever the machine. libtest's default is one per CPU, and some targets build
# a whole app per test (`TestApp::new`, a pool of up to 25 connections each):
# on a 32 core workstation that is more connections than the 100 the Postgres
# service allows, and the run fails with `PoolTimedOut` for a reason CI never
# sees. Pinned, a local run of this script is the run CI does.
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-4}"

# CI sets RUST_BACKTRACE=1, which a panic's backtrace needs and this keeps. It
# also makes every `anyhow` error walk the stack as it is made, the many that
# are expected and handled included: a fifth of an app start's CPU (B686).
export RUST_LIB_BACKTRACE="${RUST_LIB_BACKTRACE:-0}"

# Each test's own time, so the 30 s budget applies to a test and not to the
# target it sits in: a target of many quick tests is not over budget for being
# long, and a slow test is named. libtest prints it with `--report-time`, which
# a stable toolchain accepts only when the test process sees RUSTC_BOOTSTRAP.
# It is set through a runner, so the test process gets it and the compiler does
# not: build scripts read RUSTC_BOOTSTRAP to switch on nightly-only code, and
# setting it for the build would change what is built and rebuild everything.
# The runner is given as the host target's CARGO_TARGET_<TRIPLE>_RUNNER rather
# than `--config`, which `cargo llvm-cov` refuses.
HOST=$(rustc -vV | sed -n 's/^host: //p')
if [ -z "$HOST" ]; then
  echo "::error::could not read the host target from rustc -vV"
  exit 1
fi
RUNNER_VAR="CARGO_TARGET_$(printf '%s' "$HOST" | tr '[:lower:]-' '[:upper:]_')_RUNNER"
export "$RUNNER_VAR=env RUSTC_BOOTSTRAP=1"

CARGO_TEST="${CARGO_TEST:-cargo test}"

# THE BUNDLE. Every trovato-kernel target of this shard is compiled into ONE
# test binary, `ci_shard_bundle`, and each is then run on its own from it:
# one process per target, one target after another, its own tests and no
# others, as `cargo test` ran them from their own binaries. What a target
# proves and what it shares a process or the database with is unchanged;
# only the compiling and linking is paid once instead of once per target.
# That was most of a shard's first pass: 356 targets at about 3.2 s each
# (`@per_target` in .config/ci-test-weights.txt), every one a separate crate
# instantiating the same generic code of the fixture, axum, sqlx and tokio,
# and a separate link of a ~170 MB binary. Measured locally (B488), 39 small
# targets took 146 CPU-seconds and 17 s to build at `-j4`; the same files as
# one bundle, 13 CPU-seconds and 8 s.
#
# The bundle is a generated file, crates/kernel/tests/ci_shard_bundle_<shard>.rs,
# with one `#[path = "<the target's source>"] mod <target>;` per target, the
# source path cargo metadata gives, so the test files themselves are
# untouched and each is still its own target for a local `cargo test`. A
# module loaded through `#[path]` resolves its own `mod common;` against the
# directory of its file, as the standalone target does. A kernel target whose
# name is not a Rust identifier, or whose source is not a `.rs` file, is not
# bundled and runs from its own binary. The file is removed when this script
# exits; a copy is kept in the target directory and restored with its
# original modification time when the second pass writes the same content,
# so cargo does not rebuild the bundle for it. Each shard has its own file
# and its own directory under the target directory, so two shards run at
# once from one checkout (locally, say) do not touch each other's; the same
# shard twice at once is not supported. While the file exists, a local
# `cargo test` of the whole kernel would also build and run it.
#
# A target is selected in the bundle by its exact test names (`--list`, then
# `--exact`), not by a `<target>::` filter, which as a substring would also
# match a target whose name ends in another's. Its output is relabelled as
# the target's own (`Running tests/<target>.rs`, test names without the
# module prefix), so the timings, the slow test budget and its allowlist see
# the same names as before.
#
# Only for `cargo test`, the default. The Coverage job runs this script with
# `cargo test` too, under the environment `cargo llvm-cov show-env` sets, so
# the bundle and the processes started from it are instrumented and write
# their profiles where the report reads them (scripts/ci-coverage-shard.sh).
# BUNDLE=0 turns the bundle off.
if [ -z "${BUNDLE:-}" ]; then
  if [ "$CARGO_TEST" = "cargo test" ]; then BUNDLE=1; else BUNDLE=0; fi
fi
# The prebuilt binaries are the bundle and `cargo test`'s own, so the two
# modes that use them take neither BUNDLE=0 nor another CARGO_TEST.
if { [ -n "$PREBUILD" ] || [ -n "$PREBUILT" ]; } && { [ "$BUNDLE" != 1 ] || [ "$CARGO_TEST" != "cargo test" ]; }; then
  echo "::error::PREBUILD and PREBUILT use the bundle and cargo test: unset BUNDLE and CARGO_TEST"
  exit 1
fi
BUNDLE_NAME="ci_shard_bundle_$SHARD"
# Where the kernel package is; its tests' own checks (scripts/ci-scripts-test.sh)
# point it elsewhere.
KERNEL_DIR="${KERNEL_DIR:-$ROOT/crates/kernel}"
if [ "$BUNDLE" = 1 ]; then
  SPLIT=$(printf '%s\n' "$MINE" | BUNDLEABLE="$BUNDLEABLE" awk '
    BEGIN { n = split(ENVIRON["BUNDLEABLE"], r, "\n"); for (i = 1; i <= n; i++) { split(r[i], f, " "); src[f[1]] = f[2] } }
    NF { if ($1 == "trovato-kernel" && ($2 in src)) print "B", $2, src[$2]; else print "R", $1, $2 }')
  BUNDLED=$(printf '%s\n' "$SPLIT" | awk '$1 == "B" {print $2}')
  REST=$(printf '%s\n' "$SPLIT" | awk '$1 == "R" {print $2, $3}')
else
  BUNDLED=""
  REST="$MINE"
fi

STASH_DIR="${CARGO_TARGET_DIR:-$ROOT/target}/ci-bundle/$SHARD"
mkdir -p "$STASH_DIR"

# BUNDLE_PARTS, PREBUILD only: how many bundles the kernel's targets are
# split into, each target or group to the bundle with the fewest targets so far,
# in name order (round robin, but for the groups), as ci_shard_bundle_all_1 to
# _N (one, the default, is ci_shard_bundle_all). rustc checks one crate on one core,
# so one bundle of every target is minutes of a single core while the
# others idle; a few parts compile side by side. A fixed number, not the
# shard count: the build must not depend on how the tests are shared out.
PARTS="${BUNDLE_PARTS:-1}"
case "$PARTS" in '' | *[!0-9]* | 0) echo "::error::BUNDLE_PARTS must be a number from 1: '$PARTS'"; exit 1 ;; esac
if [ "$PARTS" != 1 ] && [ -z "$PREBUILD" ]; then
  echo "::error::BUNDLE_PARTS splits the PREBUILD bundle only"
  exit 1
fi
# PARTOF: `<target> <bundle name>` for every bundled target of this run.
if [ "$PARTS" = 1 ]; then
  PARTOF=$(printf '%s\n' "$BUNDLED" | awk -v b="$BUNDLE_NAME" 'NF { print $1, b }')
else
  PARTOF=$(printf '%s\n' "$BUNDLED" | GROUPED="$GROUPED" awk -v b="$BUNDLE_NAME" -v n="$PARTS" '
    BEGIN { k = split(ENVIRON["GROUPED"], r, "\n"); for (i = 1; i <= k; i++) if (split(r[i], f, " ") == 2) group[f[1]] = f[2] }
    NF { t[++c] = $1; u[c] = ($1 in group) ? "group " group[$1] : $1; size[u[c]]++ }
    END {
      for (i = 1; i <= c; i++) {
        if (!(u[i] in part)) {
          to = 1
          for (p = 2; p <= n; p++) if (held[p] + 0 < held[to] + 0) to = p
          part[u[i]] = to; held[to] += size[u[i]]
        }
        print t[i], b "_" part[u[i]]
      }
    }')
fi
BUNDLES=$(printf '%s\n' "$PARTOF" | awk 'NF { print $2 }' | sort -u)

if [ -n "$BUNDLED" ] && [ -z "$PREBUILT" ]; then
  for b in $BUNDLES; do
    {
      echo "//! Generated by scripts/ci-test-shard.sh for one CI shard (or, as"
      echo "//! ci_shard_bundle_all, for every shard), and removed when it exits:"
      echo "//! the shard's kernel targets compiled as one binary."
      echo "//! Never committed (.gitignore); see the script for why."
      printf '%s\n' "$SPLIT" | PARTOF="$PARTOF" awk -v b="$b" '
        BEGIN { n = split(ENVIRON["PARTOF"], r, "\n"); for (i = 1; i <= n; i++) { split(r[i], f, " "); part[f[1]] = f[2] } }
        $1 == "B" && part[$2] == b { printf "\n#[path = \"%s\"]\nmod %s;\n", $3, $2 }'
    } > "$STASH_DIR/next.rs"
    if ! cmp -s "$STASH_DIR/next.rs" "$STASH_DIR/$b.rs"; then
      mv "$STASH_DIR/next.rs" "$STASH_DIR/$b.rs"
    fi
    BUNDLE_SRC="$BUNDLE_SRC
$KERNEL_DIR/tests/$b.rs"
    cp -p "$STASH_DIR/$b.rs" "$KERNEL_DIR/tests/$b.rs"
  done
fi

if [ "$BUNDLE" != 1 ]; then
  FLAGS=$(printf '%s\n' "$MINE" | awk '{printf " --test %s", $2}')
  echo "::group::$CARGO_TEST --workspace$FLAGS"
  # Unquoted on purpose: CARGO_TEST and FLAGS are built-up argument lists.
  # shellcheck disable=SC2086
  # MINE goes in through the environment: BSD awk refuses a newline in `-v`.
  # --no-fail-fast: one failing target must not hide the targets after it.
  $CARGO_TEST --no-fail-fast --workspace $FLAGS -- -Z unstable-options --report-time 2>&1 \
    | MINE="$MINE" awk -v targets="$TIMINGS_FILE" -v tests="$TEST_TIMINGS_FILE" -f "$ROOT/scripts/ci-test-timings.awk"
  echo "::endgroup::"
  df -h /
  exit 0
fi

REST_FLAGS=$(printf '%s\n' "$REST" | awk 'NF {printf " --test %s", $2}')
BUILD_FLAGS="$REST_FLAGS"
for b in $BUNDLES; do BUILD_FLAGS="$BUILD_FLAGS --test $b"; done

# Built first, every binary of the shard in one cargo invocation (above for
# why one), so the time each target reports is its tests' alone. cargo's
# own messages go to the log as they always did; the JSON on stdout names
# the bundle's executable. With PREBUILT, nothing is built: the manifest
# names the binaries.
if [ -z "$PREBUILT" ]; then
  # PREBUILD: cargo's own report of where the time went, for
  # scripts/ci-slow-build.sh, in <target dir>/cargo-timings/cargo-timing.html.
  # Its dated copies are not kept: a self hosted slot's target/ outlives the job.
  TIMINGS_FLAG=""
  if [ -n "$PREBUILD" ]; then
    TIMINGS_FLAG=--timings
    find "${CARGO_TARGET_DIR:-$ROOT/target}/cargo-timings" -name 'cargo-timing-*.html' -exec rm -f {} + 2> /dev/null || true
  fi
  echo "::group::cargo test --no-run --workspace$BUILD_FLAGS"
  # shellcheck disable=SC2086 # BUILD_FLAGS is a built-up argument list
  if ! cargo test --no-run $TIMINGS_FLAG --workspace $BUILD_FLAGS --message-format json-render-diagnostics > "$STASH_DIR/artifacts.json"; then
    echo "::error::building shard $SHARD's test binaries failed (above)"
    exit 1
  fi
  echo "::endgroup::"
fi

# executable <target name>: the test executable cargo built for it.
executable() {
  jq -r --arg n "$1" 'select(.reason? == "compiler-artifact" and .target.name == $n and .executable != null) | .executable' "$STASH_DIR/artifacts.json" 2>/dev/null | tail -1
}

# THE PREBUILT MANIFEST, written by PREBUILD and read by PREBUILT: one line
# per binary or bundled target, every path absolute, as cargo gave it.
#
#   bundle <executable>                          a bundle (BUNDLE_PARTS)
#   module <target> <executable>                 a kernel target, and the
#                                                bundle that holds it
#   test <package> <target> <executable> <dir>   a target outside the bundle,
#                                                and its package directory
#   bin <executable>                             a binary the tests start
#                                                (CARGO_BIN_EXE_<name>)
#
# Every target the build was given is named, so a shard given a target the
# build did not have fails rather than running none of its tests.
#
# The paths are the build's own, compiled into the binaries too (a test's
# CARGO_MANIFEST_DIR and CARGO_BIN_EXE_<name>, and the fixture finds the
# target directory from its own executable's path), so the binaries run
# where they were built: CI's runners check out every job at the same path.
# The packing and unpacking is the workflow's (.github/workflows/ci.yml,
# Build tests); this script only names what to pack.
if [ -n "$PREBUILD" ]; then
  {
    for b in $BUNDLES; do
      exe=$(executable "$b")
      [ -n "$exe" ] || { echo "::error::cargo built no $b binary" >&2; exit 1; }
      echo "bundle $exe"
      printf '%s\n' "$PARTOF" | awk -v b="$b" -v e="$exe" '$2 == b { print "module", $1, e }'
    done
    printf '%s\n' "$REST" | while read -r pkg t; do
      [ -n "$t" ] || continue
      line=$(jq -r --arg n "$t" 'select(.reason? == "compiler-artifact" and .target.name == $n and (.target.kind | index("test")) and .executable != null) | "\(.executable) \(.manifest_path)"' "$STASH_DIR/artifacts.json" | tail -1)
      [ -n "$line" ] || { echo "::error::cargo built no binary for $pkg's $t" >&2; exit 1; }
      # shellcheck disable=SC2086 # two fields, split on purpose
      set -- $line
      echo "test $pkg $t $1 $(dirname "$2")"
    done
    jq -r 'select(.reason? == "compiler-artifact" and (.target.kind | index("bin")) and .executable != null) | "bin \(.executable)"' "$STASH_DIR/artifacts.json" | sort -u
  } > "$PREBUILD.next"
  if [ "$(grep -c '^module ' "$PREBUILD.next" || true)" -ne "$(printf '%s\n' "$BUNDLED" | grep -c . || true)" ] \
    || [ "$(grep -c '^test ' "$PREBUILD.next" || true)" -ne "$(printf '%s\n' "$REST" | grep -c . || true)" ]; then
    echo "::error::the manifest does not name every target (above)"
    exit 1
  fi
  mv "$PREBUILD.next" "$PREBUILD"
  echo "wrote $PREBUILD: $(grep -c '^module ' "$PREBUILD" || true) kernel target(s) in $(grep -c '^bundle ' "$PREBUILD" || true) bundle(s), $(grep -c '^test ' "$PREBUILD" || true) other target(s), $(grep -c '^bin ' "$PREBUILD" || true) binary(ies)"
  df -h /
  exit 0
fi

# prebuilt <kind> [<target>]: a manifest line's fields after the kind, for
# PREBUILT; for a `module` or `test` line, the one for that target.
prebuilt() {
  awk -v k="$1" -v t="${2:-}" '
    $1 == k && (t == "" || (k == "module" && $2 == t) || (k == "test" && $3 == t)) { $1 = ""; sub(/^ /, ""); print; exit }' "$PREBUILT"
}
if [ -n "$PREBUILT" ] && [ ! -r "$PREBUILT" ]; then
  echo "::error::cannot read the prebuilt manifest $PREBUILT"
  exit 1
fi

# run_bundled <target>: one target's tests from the bundle that holds it, in
# a process of their own, labelled as the target's (see THE BUNDLE above).
# Its lines pass on as they come (flushed each line, not held in a pipe's
# buffer until the target ends), so the log, and the Coverage watchdog's dump
# of it, shows a target still running. The process gets what cargo gives a
# test process that these tests read:
# the package directory as its working directory, CARGO_MANIFEST_DIR and
# CARGO.
run_bundled() {
  local t=$1 names bin
  echo "     Running tests/$t.rs (ci_shard_bundle::$t)"
  # Every bundled target has a names file (below), empty when it has no
  # tests; a missing or unreadable one is a failure, not a target of none.
  if [ ! -r "$STASH_DIR/names/$t" ] || ! names=$(cat "$STASH_DIR/names/$t"); then
    echo "::error::no test list for $t in the bundle"
    return 1
  fi
  if [ -z "$names" ]; then
    # Nothing to select: `--exact` with no names would run every test.
    printf '\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n'
    return 0
  fi
  bin=$(cat "$STASH_DIR/owner/$t")
  # shellcheck disable=SC2086 # one argument per test name
  (cd "$KERNEL_DIR" && env RUSTC_BOOTSTRAP=1 CARGO_MANIFEST_DIR="$KERNEL_DIR" CARGO="$(command -v cargo)" \
    "$bin" --exact $names -Z unstable-options --report-time 2>&1) \
    | awk -v p="test $t::" '{ if (index($0, p) == 1) $0 = "test " substr($0, length(p) + 1); print; fflush() }'
}

# RUNS: what the shard's bundled targets run as, one process a line: `<group>
# <target>...`, or `- <target>` for a target on its own. A group runs where its
# first target would have; one left with a single target (ONLY) is no group, and
# with the groups off none is.
RUNS=$(printf '%s\n' "$BUNDLED" | GROUPED="$GROUPED" awk -v on="$GROUP_TARGETS" '
  BEGIN { k = split(ENVIRON["GROUPED"], r, "\n"); for (i = 1; i <= k; i++) if (split(r[i], f, " ") == 2) group[f[1]] = f[2] }
  !NF { next }
  { g = (on && ($1 in group)) ? group[$1] : "-"; if (g != "-" && (g in at)) { all[at[g]] = all[at[g]] " " $1; many[at[g]] = 1; next }
    all[++n] = $1; name[n] = g; if (g != "-") at[g] = n }
  END { for (i = 1; i <= n; i++) print (many[i] ? name[i] : "-"), all[i] }')

# run_group <group> <target>...: the tests of all these targets in one process,
# so they share one app, each target reported as run_bundled reports it
# (scripts/ci-test-group.awk, which also fails the group when a listed test did
# not report). The process has the same threads as any target's.
run_group() {
  local g=$1 t names="" bin="" b
  shift
  echo "group $g: $# targets in one process: $*"
  for t in "$@"; do
    if [ ! -r "$STASH_DIR/names/$t" ]; then
      echo "::error::no test list for $t in the bundle"
      return 1
    fi
    b=$(cat "$STASH_DIR/owner/$t")
    if [ -n "$bin" ] && [ "$b" != "$bin" ]; then
      echo "::error::group $g is in more than one bundle, so it cannot share a process: build it with the same $TEST_GROUPS"
      return 1
    fi
    bin=$b
    names="$names $(tr '\n' ' ' < "$STASH_DIR/names/$t")"
  done
  if [ -z "$(printf '%s' "$names" | tr -d ' ')" ]; then
    # Nothing to select: `--exact` with no names would run every test.
    for t in "$@"; do run_bundled "$t" || return 1; done
    return 0
  fi
  # shellcheck disable=SC2086 # one argument per test name
  (cd "$KERNEL_DIR" && env RUSTC_BOOTSTRAP=1 CARGO_MANIFEST_DIR="$KERNEL_DIR" CARGO="$(command -v cargo)" \
    "$bin" --exact $names -Z unstable-options --report-time 2>&1) \
    | GROUP="$g" MEMBERS="$*" TESTS="$names" awk -v threads="$RUST_TEST_THREADS" -f "$ROOT/scripts/ci-test-group.awk"
}

if [ -n "$BUNDLED" ]; then
  # owner/<target>: the bundle that holds it. Built here, the one bundle;
  # prebuilt, the manifest's `module` line, which every bundled target of
  # the shard must have.
  rm -rf "$STASH_DIR/names" "$STASH_DIR/owner"
  mkdir "$STASH_DIR/names" "$STASH_DIR/owner"
  if [ -n "$PREBUILT" ]; then
    for t in $BUNDLED; do
      bin=$(prebuilt module "$t" | awk '{ print $2 }')
      if [ -z "$bin" ]; then
        echo "::error::the prebuilt manifest $PREBUILT has no bundle holding $t"
        exit 1
      fi
      printf '%s\n' "$bin" > "$STASH_DIR/owner/$t"
    done
  else
    bin=$(executable "$BUNDLE_NAME")
    for t in $BUNDLED; do printf '%s\n' "$bin" > "$STASH_DIR/owner/$t"; done
  fi
  # The tests of each bundle the shard runs from, listed once and split by
  # target into names/<target>, one file for every bundled target (empty for
  # a target with no tests). A listing that fails or names no test at all
  # fails the shard: an empty list would otherwise read as targets with
  # nothing to run.
  for t in $BUNDLED; do : > "$STASH_DIR/names/$t"; done
  cat "$STASH_DIR"/owner/* | sort -u > "$STASH_DIR/bins"
  while read -r bin; do
    if [ -z "$bin" ] || [ ! -x "$bin" ]; then
      echo "::error::no bundle binary $bin${PREBUILT:+ (from $PREBUILT)}"
      exit 1
    fi
    if ! "$bin" --list --format terse > "$STASH_DIR/list.txt"; then
      echo "::error::listing the tests of $(basename "$bin") failed"
      exit 1
    fi
    awk -v d="$STASH_DIR/names" '
      / test$/ && index($0, "::") {
        sub(/: test$/, ""); m = substr($0, 1, index($0, "::") - 1)
        # One file open at a time: BSD awk limits how many a program holds.
        if (m != last) { if (last != "") close(d "/" last); last = m }
        print >> (d "/" m); n++
      }
      END { exit n == 0 }' "$STASH_DIR/list.txt" || {
      echo "::error::$(basename "$bin") lists no tests"
      exit 1
    }
  done < "$STASH_DIR/bins"
fi

echo "::group::run this shard's targets"
# MINE goes in through the environment: BSD awk refuses a newline in `-v`.
# --no-fail-fast, and every bundled target runs whatever the one before it
# did: one failing target must not hide the targets after it. The group exits
# non-zero if any did, and pipefail carries that, or the timings' own
# failure, out of the pipeline.
RESULT=0
{
  failed=0
  if [ -n "$REST_FLAGS" ] && [ -n "$PREBUILT" ]; then
    # Each from the binary the manifest names, as `cargo test` runs it: in
    # its package directory, with CARGO_MANIFEST_DIR and CARGO, and the
    # line `cargo test` prints before it, which the timings read.
    while read -r pkg t; do
      [ -n "$t" ] || continue
      # shellcheck disable=SC2046 # the manifest's fields, split on purpose
      set -- $(prebuilt test "$t")
      if [ "$#" -ne 4 ] || [ "$1" != "$pkg" ] || [ ! -x "$3" ]; then
        echo "::error::the prebuilt manifest $PREBUILT has no binary for $pkg's $t"
        failed=1
        continue
      fi
      echo "     Running tests/$t.rs ($3)"
      (cd "$4" && env RUSTC_BOOTSTRAP=1 CARGO_MANIFEST_DIR="$4" CARGO="$(command -v cargo)" \
        "$3" -Z unstable-options --report-time 2>&1) || failed=1
    done <<EOF
$REST
EOF
  elif [ -n "$REST_FLAGS" ]; then
    # shellcheck disable=SC2086
    cargo test --no-fail-fast --workspace $REST_FLAGS -- -Z unstable-options --report-time 2>&1 || failed=1
  fi
  # On descriptor 3, so a test's own standard input is what it was.
  while read -r g members <&3; do
    [ -n "$members" ] || continue
    # shellcheck disable=SC2086 # one argument per target
    if [ "$g" = - ]; then run_bundled "$members"; else run_group "$g" $members; fi || failed=1
  done 3<<EOF
$RUNS
EOF
  exit "$failed"
} | MINE="$MINE" awk -v targets="$TIMINGS_FILE" -v tests="$TEST_TIMINGS_FILE" -f "$ROOT/scripts/ci-test-timings.awk" || RESULT=1
echo "::endgroup::"

df -h /
if [ "$RESULT" != 0 ]; then
  echo "::error::a target of shard $SHARD failed (above)"
  exit 1
fi
