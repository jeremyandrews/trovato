#!/usr/bin/env bash
#
# One Coverage shard: its part of the unit tests (shard 1 the library targets,
# shard 2 the binary targets) and its share of the integration targets, all
# built with coverage instrumentation, then the shard's lcov report.
#
#   SHARD=1 TOTAL_SHARDS=6 ./scripts/ci-coverage-shard.sh
#
# Both parts always run. A failing unit target must not hide the integration
# targets after it, which nothing else in the shard runs (B371): the shell
# used to stop at the first failure under `set -e`. The shard fails if either
# part failed, and the report is written only when both passed.
#
# THE SPLIT. Shard 1 takes about five minutes more than the others before and
# after its integration targets: it builds the kernel's library a second time
# as an instrumented test binary, runs the 4,000 odd library tests, and merges
# a profile from each of their processes into its report. So it gets fewer
# integration targets: COVERAGE_OFFSETS=1 has scripts/ci-test-shard.sh start
# it at the `@coverage_shard1` seconds of .config/ci-test-weights.txt. The unit
# tests are not split over the shards, as each shard would then build that
# binary (B219c). Shard 2's binary targets cost it only seconds, no offset.
#
# THE INSTRUMENTED BUILD. `cargo llvm-cov show-env` sets the environment
# under which a plain `cargo test` or `cargo nextest run` builds instrumented
# binaries and every test process writes its profile where `cargo llvm-cov
# report` reads it. So the integration targets run exactly as in the Test
# job: the shard's kernel targets compiled as ONE binary, the bundle of
# scripts/ci-test-shard.sh, each target then run from it in a process of its
# own. Until B575f the shard ran `cargo llvm-cov test`, which built every
# target as its own binary: about 95 instrumented binaries a shard, each
# linking the whole kernel, which was half of a green shard's time, filled
# some 60 GB of the runner's disk, and on a slow runner took the shard past
# the job's limit. The build stays in `<target>/llvm-cov-target`, where
# `cargo llvm-cov` kept it, so the job's cache still finds it.
#
# Two things the bundle needs that a target of its own got for free. Its
# crate must be instrumented: show-env lists the crates to instrument before
# the bundle exists, so its name is added to that list here (a generic kernel
# function a test instantiates is compiled into the test's crate, and counted
# only if that crate is). And `cargo llvm-cov report` must read its binary:
# the report reads only the binaries of targets cargo metadata names, so the
# bundle's generated source is kept (KEEP_BUNDLE) until the report is written,
# and removed then. The list is cargo-llvm-cov's own variable; if a release
# drops it, the shard fails rather than report less. A shard whose
# integration part wrote no profile at all fails too.
#
# Each part starts with a `ci-coverage-shard: <phase>` line, which
# scripts/ci-watchdog.sh (the step's wrapper in CI) reports with the time.
#
# CI_TEST_SHARD names the integration runner, scripts/ci-test-shard.sh unless
# set; scripts/ci-scripts-test.sh points it at a stub.
set -uo pipefail

SHARD="${SHARD:?SHARD must be set}"
ROOT=$(cd "$(dirname "$0")/.." && pwd)
RUN_SHARD="${CI_TEST_SHARD:-$ROOT/scripts/ci-test-shard.sh}"

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}/llvm-cov-target"
ENV_SH=$(cargo llvm-cov show-env --sh) || exit 1
eval "$ENV_SH"
if [ -z "${LLVM_PROFILE_FILE:-}" ] || [ -z "${CARGO_LLVM_COV_TARGET_DIR:-}" ] \
  || [ -z "${__CARGO_LLVM_COV_RUSTC_WRAPPER_CRATE_NAMES:-}" ]; then
  echo "::error::cargo llvm-cov show-env set no LLVM_PROFILE_FILE, CARGO_LLVM_COV_TARGET_DIR or crate list (see THE INSTRUMENTED BUILD above)"
  exit 1
fi
BUNDLE_RS="$ROOT/crates/kernel/tests/ci_shard_bundle_$SHARD.rs"
export __CARGO_LLVM_COV_RUSTC_WRAPPER_CRATE_NAMES="$__CARGO_LLVM_COV_RUSTC_WRAPPER_CRATE_NAMES,ci_shard_bundle_$SHARD"
trap 'rm -f "$BUNDLE_RS"' EXIT

cargo llvm-cov clean --workspace || exit 1

unit=0
case "$SHARD" in
  1 | 2) echo "ci-coverage-shard: unit tests" ;;
esac
case "$SHARD" in
  1) cargo nextest run --no-fail-fast --workspace --lib || unit=$? ;;
  2) cargo nextest run --no-fail-fast --workspace --bins || unit=$? ;;
esac

# profiles: how many profile files the test processes have written so far.
profiles() { find "$CARGO_LLVM_COV_TARGET_DIR" -maxdepth 1 -name '*.profraw' -type f 2>/dev/null | wc -l | tr -d ' '; }

integration=0
echo "ci-coverage-shard: integration targets"
before=$(profiles)
CARGO_TEST="cargo test" COVERAGE_OFFSETS=1 BUNDLE=1 KEEP_BUNDLE=1 "$RUN_SHARD" || integration=$?
if [ "$integration" -eq 0 ] && [ "$(profiles)" -le "$before" ]; then
  echo "::error::the integration targets wrote no coverage profile to $CARGO_LLVM_COV_TARGET_DIR (see THE INSTRUMENTED BUILD above)"
  integration=1
fi

if [ "$unit" -ne 0 ] || [ "$integration" -ne 0 ]; then
  [ "$unit" -ne 0 ] && echo "::error::the shard's unit tests failed (exit $unit)"
  [ "$integration" -ne 0 ] && echo "::error::the shard's integration tests failed (exit $integration)"
  exit 1
fi
echo "ci-coverage-shard: report"
# A test that kills a child process at a random moment (incremental.rs) can leave
# a profile file with a corrupt header, and one bad file fails the whole merge.
# A healthy shard goes straight to the report. Only when the report fails are the
# profiles checked, and only a file llvm-profdata reports as having a corrupt
# header (checked by merging it alone, as `show` did not catch it in run 48288747984) is dropped; any other failure stays a failure with its diagnostic.
# A failed report must fail the shard even when it leaves an lcov.info behind
# (empty, partial, or a previous run's): the summary below reads whatever is
# there, so the report's own status decides, and the file starts absent.
rm -f lcov.info
if ! cargo llvm-cov report --lcov --output-path lcov.info; then
  PROFDATA=$(find "$(rustc --print sysroot)" -name llvm-profdata -type f 2>/dev/null | head -n 1)
  dropped=0
  if [ -n "$PROFDATA" ]; then
    while read -r f; do
      # Captured first: the merge exits nonzero on a bad file, and under pipefail
      # that would fail the pipeline even when grep matches.
      merged=$("$PROFDATA" merge -sparse "$f" -o /dev/null 2>&1 || true)
      if grep -q "file header is corrupt" <<<"$merged"; then
        echo "::warning::dropping profile file with a corrupt header: $f"
        rm -f "$f"
        dropped=1
      fi
    done < <(find "$CARGO_LLVM_COV_TARGET_DIR" -name '*.profraw' -type f 2>/dev/null)
  fi
  [ "$dropped" -eq 1 ] || exit 1
  rm -f lcov.info
  cargo llvm-cov report --lcov --output-path lcov.info || exit 1
fi
# What the report holds, so a shard's coverage can be compared run to run.
awk -F'[:,]' '/^SF:/ { f++ } /^LF:/ { lf += $2 } /^LH:/ { lh += $2 }
  END { printf "Coverage report: covers %d of %d lines in %d files\n", lh, lf, f }' lcov.info
