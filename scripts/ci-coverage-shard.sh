#!/usr/bin/env bash
#
# One Coverage shard: its part of the unit tests (shard 1 the library targets,
# shard 2 the binary targets) and its share of the integration targets, all
# under `cargo llvm-cov --no-report`, then the shard's lcov report.
#
#   SHARD=1 TOTAL_SHARDS=4 ./scripts/ci-coverage-shard.sh
#
# Both parts always run. A failing unit target must not hide the integration
# targets after it, which nothing else in the shard runs (B371): the shell
# used to stop at the first failure under `set -e`. The shard fails if either
# part failed, and the report is written only when both passed.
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

cargo llvm-cov clean --workspace || exit 1

unit=0
case "$SHARD" in
  1 | 2) echo "ci-coverage-shard: unit tests" ;;
esac
case "$SHARD" in
  1) cargo llvm-cov nextest --no-report --no-fail-fast --workspace --lib || unit=$? ;;
  2) cargo llvm-cov nextest --no-report --no-fail-fast --workspace --bins || unit=$? ;;
esac

integration=0
echo "ci-coverage-shard: integration targets"
CARGO_TEST="cargo llvm-cov --no-report" "$RUN_SHARD" || integration=$?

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
    done < <(find "$ROOT/target/llvm-cov-target" -name '*.profraw' -type f 2>/dev/null)
  fi
  [ "$dropped" -eq 1 ] || exit 1
  cargo llvm-cov report --lcov --output-path lcov.info
fi
