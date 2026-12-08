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
# CI_TEST_SHARD names the integration runner, scripts/ci-test-shard.sh unless
# set; scripts/ci-scripts-test.sh points it at a stub.
set -uo pipefail

SHARD="${SHARD:?SHARD must be set}"
ROOT=$(cd "$(dirname "$0")/.." && pwd)
RUN_SHARD="${CI_TEST_SHARD:-$ROOT/scripts/ci-test-shard.sh}"

cargo llvm-cov clean --workspace || exit 1

unit=0
case "$SHARD" in
  1) cargo llvm-cov nextest --no-report --no-fail-fast --workspace --lib || unit=$? ;;
  2) cargo llvm-cov nextest --no-report --no-fail-fast --workspace --bins || unit=$? ;;
esac

integration=0
CARGO_TEST="cargo llvm-cov --no-report" "$RUN_SHARD" || integration=$?

if [ "$unit" -ne 0 ] || [ "$integration" -ne 0 ]; then
  [ "$unit" -ne 0 ] && echo "::error::the shard's unit tests failed (exit $unit)"
  [ "$integration" -ne 0 ] && echo "::error::the shard's integration tests failed (exit $integration)"
  exit 1
fi
cargo llvm-cov report --lcov --output-path lcov.info
