#!/usr/bin/env bash
# Print a replacement weights file from downloaded shard directories.
set -euo pipefail
export LC_ALL=C
root=$(cd "$(dirname "$0")/.." && pwd)
weights=${WEIGHTS:-$root/.config/ci-test-weights.txt}
budget=$root/scripts/ci-time-budgets.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
[ "$#" -gt 0 ] || exit 2
"$budget" samples "$@" | sort -k1,1 -k2,2n > "$tmp/samples"
[ -s "$tmp/samples" ] || exit 1
awk '
  function median() {
    if (n) printf "%s %.1f\n", key, (v[int((n+1)/2)] + v[int((n+2)/2)]) / 2
  }
  $1 != key { median(); key=$1; n=0 }
  { v[++n]=$2 }
  END { median() }
' "$tmp/samples" > "$tmp/median"
awk '/^# Source / { skip=1; print "# Source is the main runs listed in the refresh pull request." }
  /^$/ { skip=0 }
  /^[^#@[:space:]]/ { exit }
  !skip { print }' "$weights" > "$tmp/header"
# Start with the existing scales, then refit until the index stabilizes.
awk 'NF==3 && $1 !~ /^[#@]/' "$weights" > "$tmp/scales"
for round in {1..20}; do
  cat "$tmp/header" > "$tmp/next"
  awk 'FILENAME==ARGV[1] { s[$1]=$3; next }
    { print $0 (($1 in s) ? " " s[$1] : "") }' "$tmp/scales" "$tmp/median" >> "$tmp/next"
  if cmp -s "$tmp/current" "$tmp/next"; then cat "$tmp/next"; exit 0; fi
  mv "$tmp/next" "$tmp/current"
  WEIGHTS="$tmp/current" "$budget" fit "$@" > "$tmp/scales"
done
echo "Scale fit did not converge" >&2
exit 1
