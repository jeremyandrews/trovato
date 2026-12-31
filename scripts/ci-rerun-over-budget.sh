#!/usr/bin/env bash
# After a Test shard's only pass (B575bx): runs again, on the same database,
# each target that would fail the run on that pass, so the budgets judge it by
# the faster of two passes, as they judge every target on `main`. What is over
# a limit and only warns costs no second run (B575ch).
#
#   SHARD=1 TOTAL_SHARDS=6 PREBUILT=<manifest> ./scripts/ci-rerun-over-budget.sh target/ci-timings
#
# The directory holds `pass-1.txt`, `pass-1.tests` and `pass-1.time`, and a
# `passes.txt` of 1. Writes `again.list`, the targets run again, one a line and
# often none, and `again.txt`, `again.tests` and `again.time`, their
# timings and the seconds the run took, which scripts/ci-time-budgets.sh reads
# (its `two-passes`). Which targets those are is the gates' own verdict: the slow
# test and the target budget, and every target when the shard is over its wall
# ceiling. A target that fails when it runs again fails here. SHARD_SCRIPT is the shard
# script, for the tests.
set -euo pipefail

[ $# = 1 ] || { echo "usage: ci-rerun-over-budget.sh <timings directory>" >&2; exit 2; }
dir=$1
here=$(cd "$(dirname "$0")" && pwd)
rm -f "$dir/again.list" "$dir/again.txt" "$dir/again.tests" "$dir/again.time"
over=$("$here/ci-time-budgets.sh" over "$dir" "${SHARD:?SHARD must be set}")
if [ -z "$over" ]; then
  echo "no test or target would fail the run on this pass; nothing runs again."
  : > "$dir/again.list"
  exit 0
fi
echo "over the line where it blocks on this pass, so run again on the same database:"
printf '%s\n' "$over" | sed 's/^/  /'
ONLY=$(printf '%s\n' "$over" | sed 's/^.*:://' | tr '\n' ' ') \
  TIMINGS_FILE="$dir/again.txt" TEST_TIMINGS_FILE="$dir/again.tests" PASS_TIME_FILE="$dir/again.time" \
  "${SHARD_SCRIPT:-$here/ci-test-shard.sh}"
printf '%s\n' "$over" > "$dir/again.list"
