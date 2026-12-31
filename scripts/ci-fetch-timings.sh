#!/usr/bin/env bash
# The timings of one CI run, `<dir>/test-timings-shard-N` for each of its Test
# shards, through `gh`. Fails, leaving no directory, when an artifact is gone
# or a shard's timings are not whole (scripts/ci-complete-timings.sh).
#
#   ./scripts/ci-fetch-timings.sh <run id> <dir>
set -eu
[ $# = 2 ] || { echo "usage: $0 <run id> <dir>" >&2; exit 2; }
total=$(gh run view "$1" --json jobs --jq '[.jobs[].name | select(startswith("Test (shard "))] | length') || exit 1
if gh run download "$1" -p "test-timings-shard-*" -D "$2" &&
   "$(dirname "$0")/ci-complete-timings.sh" "$2" "$total"; then
  exit 0
fi
echo "::notice::Skipping incomplete timing run $1"
rm -rf "$2"
exit 1
