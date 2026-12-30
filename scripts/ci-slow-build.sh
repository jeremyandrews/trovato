#!/usr/bin/env bash
# Says so when a build has grown slow, and which parts of it took the time.
#
#   ci-slow-build.sh SECONDS LIMIT TIMINGS.html
#
# SECONDS is what the build took, LIMIT what it may take before anybody needs
# to look, and TIMINGS.html what `cargo ... --timings` wrote for it. Over the
# limit it prints a warning annotation with the five slowest parts, each with
# when it started, and for a library the time until what depends on it could
# start. It never fails the job: a slow build is not a broken one, and an
# unreadable report is only said to be unreadable
# (docs/testing-ci.md, "What the kernel library costs to compile").
set -uo pipefail

seconds=${1:-}
limit=${2:-}
report=${3:-}
case "${seconds:-x}${limit:-x}" in
  (*[!0-9]*) echo "::notice::ci-slow-build.sh: no build time to judge ('$seconds' against '$limit')"; exit 0 ;;
esac
if [ "$seconds" -le "$limit" ]; then
  echo "the build took $seconds s, inside the $limit s after which this step warns"
  exit 0
fi
# The report holds its data as `const UNIT_DATA = [...]`, one JSON array of the
# units built, ending in a line of its own. A library whose dependents started
# before it was done has `sections`, its "frontend" ending when they could.
parts=$(awk '/^const UNIT_DATA = \[/ { on = 1; sub(/^const UNIT_DATA = /, "") }
             on { line = $0; end = sub(/\];$/, "]", line); print line; if (end) exit }' "$report" 2> /dev/null \
  | jq -r 'sort_by(-.duration) | .[:5] | map(
      "\(.name)\(.target) \(.duration | round) s from second \(.start | round)"
      + (((.sections // []) | map(select(.[0] == "frontend") | .[1].end) | .[0]) as $front
         | if $front then " (\($front | round) s before its dependents start)" else "" end))
      | join("; ")' 2> /dev/null)
echo "::warning title=The integration build is slow::it took $seconds s, over the $limit s it should stay under. Slowest parts: ${parts:-unknown, its timing report could not be read}. docs/testing-ci.md, \"What the kernel library costs to compile\", says how to find the cause."
exit 0
