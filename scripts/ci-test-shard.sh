#!/usr/bin/env bash
#
# Run one shard's integration test targets, in order, against $DATABASE_URL.
#
# CI calls this twice per shard, against the same database, because the property
# worth enforcing is not "the suite passes" but "the suite passes again". A test
# that leaves a role, a usage row or a fixed-name user behind passes the first
# time and fails the second, and until the second run existed nothing in CI
# could see it.
#
#   SHARD=1 TOTAL_SHARDS=4 ./scripts/ci-test-shard.sh
#
# CARGO_TEST is the command that builds and runs them, `cargo test` unless
# set: the Coverage job runs the same partition under `cargo llvm-cov
# --no-report`, so each of its shards links only its own share of the
# instrumented test binaries.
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
if [ -n "$PASS_TIME_FILE" ]; then
  trap 'echo $(( $(date +%s) - PASS_START )) > "$PASS_TIME_FILE"' EXIT
fi

SHARD="${SHARD:?SHARD must be set}"
TOTAL_SHARDS="${TOTAL_SHARDS:?TOTAL_SHARDS must be set}"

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
# harness and runs in the `cluster` job; here it would only skip itself.
#
# Every target passes alone on a fresh database (checked 2026-11-24 by running
# each one by itself against a new `createdb`), so which shard a target lands
# in, and which targets share its database, is a scheduling decision and not a
# correctness one. That was not always so: `language_navigation_test` used to
# pass only when an earlier target in the same database had migrated the
# translation plugin, which is why this list once could not be reordered.
ALL=$(
  cargo metadata --no-deps --format-version 1 \
    | jq -r '.packages[] | .name as $p
             | .targets[] | select(.kind[] == "test")
             | "\($p) \(.name)"' \
    | grep -v ' cluster_test$' \
    | sort
)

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
# cost of each target in .config/ci-test-weights.txt, starting from the work
# each shard already carries outside this script (its `@shard` lines: the unit
# and doc tests). Index modulo three, which this replaced, put the three
# slowest targets and the unit tests on one runner and left it ten minutes
# behind the other two.
#
# Deterministic: ties go to the lower shard, and equal weights to the target
# that sorts first, so every runner computes the same partition. A target the
# weights file does not list gets the `@default` weight, so a new test file is
# still scheduled, just not cleverly until its time is recorded. Every target
# also costs `@per_target` seconds on top, for building and linking its test
# binary, which the first pass pays whatever the target's run time.
ROOT=$(cd "$(dirname "$0")/.." && pwd)
WEIGHTS="${WEIGHTS:-$ROOT/.config/ci-test-weights.txt}"
if [ ! -r "$WEIGHTS" ]; then
  echo "::error::cannot read the target weights file $WEIGHTS"
  exit 1
fi

PLAN=$(printf '%s\n' "$ALL" | awk -v n="$TOTAL_SHARDS" -v wf="$WEIGHTS" '
  BEGIN {
    dflt = 10; per = 0
    while ((getline line < wf) > 0) {
      sub(/#.*/, "", line)
      if (line !~ /[^ \t]/) continue
      k = split(line, f, " ")
      if (f[1] == "@default") dflt = f[2] + 0
      else if (f[1] == "@per_target") per = f[2] + 0
      else if (f[1] ~ /^@shard[0-9]+$/) base[substr(f[1], 7) + 0] = f[2] + 0
      else w[f[1]] = f[2] + 0
    }
  }
  { pkg[NR] = $1; tgt[NR] = $2; key = $1 "::" $2; cost[NR] = ((key in w) ? w[key] : dflt) + per }
  END {
    for (s = 1; s <= n; s++) load[s] = base[s] + 0
    for (i = 1; i <= NR; i++) done[i] = 0
    for (k = 1; k <= NR; k++) {
      best = 0
      for (i = 1; i <= NR; i++)
        if (!done[i] && (best == 0 || cost[i] > cost[best])) best = i
      done[best] = 1
      to = 1
      for (s = 2; s <= n; s++) if (load[s] < load[to]) to = s
      load[to] += cost[best]
      shard[best] = to
    }
    for (i = 1; i <= NR; i++) print shard[i], pkg[i], tgt[i], cost[i]
    for (s = 1; s <= n; s++) printf "@load %d %d\n", s, load[s]
  }')

printf '%s\n' "$PLAN" | awk '$1 == "@load" {print "  planned load, shard " $2 ": " $3 " s"}'

MINE=$(printf '%s\n' "$PLAN" | awk -v s="$SHARD" '$1 == s {print $2, $3}')

COUNT=$(printf '%s\n' "$MINE" | grep -c . || true)
if [ "$COUNT" -eq 0 ]; then
  echo "::error::shard $SHARD selected no targets out of $TOTAL"
  exit 1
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
