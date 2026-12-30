#!/usr/bin/env bash
#
# Lasting growth of the tests' time opens an issue (B575ch): after the daily
# weights refresh (.github/workflows/refresh-weights.yml), from the timings of
# the same recent green runs of `main`.
#
#   ./scripts/ci-time-issues.sh <samples> [--dry-run]
#
# <samples> holds a directory for each run, `<run id>/test-timings-shard-N`.
# Every value the gates measured of each run (scripts/ci-time-budgets.sh
# `values`) goes to crates/ci-tools' ci-time-issues, which takes the medians
# and opens or comments on the issues, labelled `ci-time`. When something is
# over its limit, one older run a day is fetched too, as far back as the
# artifacts are kept (30 days), to say what it took before; a run whose
# timings are gone or not whole is passed over.
#
# Talks to GitHub through `gh` (GH_TOKEN, GITHUB_REPOSITORY). --dry-run writes
# nothing there. Bash 3.2 safe.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
[ "$#" -ge 1 ] || { echo "usage: $0 <samples> [--dry-run]" >&2; exit 2; }
samples=$1
dry=${2:-}
case "$dry" in "" | --dry-run) ;; *) echo "usage: $0 <samples> [--dry-run]" >&2; exit 2 ;; esac
BUDGETS="${BUDGETS:-$ROOT/.config/ci-budgets.txt}"
export BUDGETS ROOT
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/values" "$WORK/kept"
export WORK

# shellcheck source=scripts/ci-tools-bin.sh
. "$ROOT/scripts/ci-tools-bin.sh"
ci_tools_build

# Newest first: `<run id> <created>`.
(cd "$ROOT" && gh run list --workflow ci.yml --event push --branch main --status success --limit 500 \
  --json databaseId,createdAt --jq '.[] | "\(.databaseId) \(.createdAt)"') > "$WORK/list"

# measure <run id> <its timings>: the run's values; fails when they cannot be read.
cat > "$WORK/measure" <<'MEASURE'
#!/usr/bin/env bash
set -eu
"$ROOT/scripts/ci-time-budgets.sh" values "$2"/test-timings-shard-* > "$WORK/values/$1.part"
mv "$WORK/values/$1.part" "$WORK/values/$1.tsv"
MEASURE
cat > "$WORK/fetch" <<'FETCH'
#!/usr/bin/env bash
"$ROOT/scripts/ci-fetch-timings.sh" "$1" "$WORK/kept/$1" && "$WORK/measure" "$1" "$WORK/kept/$1" && exit 0
echo "run $1 is passed over: its timings are not all there"
FETCH
chmod +x "$WORK/measure" "$WORK/fetch"

tool() {
  "$CI_TIME_ISSUES" --values "$WORK/values" --runs "$WORK/runs" --budgets "$BUDGETS" \
    --repo-url "${GITHUB_SERVER_URL:-https://github.com}/${GITHUB_REPOSITORY:-}" "$@"
}
# entry <run id> <recent|kept>: the run's line, when it was measured.
entry() {
  if [ -s "$WORK/values/$1.tsv" ]; then awk -v id="$1" -v w="$2" '$1 == id { print $1, $2, w }' "$WORK/list" >> "$WORK/runs"; fi
}

: > "$WORK/runs"
if [ -d "$samples" ]; then ls "$samples" > "$WORK/recent"; else : > "$WORK/recent"; fi
# A recent run that cannot be read is a broken report, not one to pass over.
# GNU xargs runs its command once on empty input, so it is not given any.
if [ -s "$WORK/recent" ]; then
  while read -r id; do echo "$id $samples/$id"; done < "$WORK/recent" | xargs -P 4 -n 2 "$WORK/measure"
fi
while read -r id; do entry "$id" recent; done < "$WORK/recent"

over=$(tool --over)
if [ -n "$over" ]; then
  echo "over the limit in the median:"
  printf '%s\n' "$over" | sed 's/^/  /'
  # The newest run of each older day, 30 days at most.
  awk -v recent="$WORK/recent" '
    BEGIN { while ((getline line < recent) > 0) skip[line] = 1 }
    { d = substr($2, 1, 10) }
    ($1 in skip) || (d in seen) { next }
    { seen[d] = 1; if (++n <= 30) print $1 }' "$WORK/list" > "$WORK/older"
  if [ -s "$WORK/older" ]; then xargs -P 4 -n 1 "$WORK/fetch" < "$WORK/older"; fi
  while read -r id; do entry "$id" kept; done < "$WORK/older"
fi

{
  echo "### Lasting growth of the tests' time"
  echo
  # shellcheck disable=SC2086 # empty, or the one flag
  tool $dry
} > "$WORK/said" || { cat "$WORK/said"; exit 1; }
cat "$WORK/said"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then cat "$WORK/said" >> "$GITHUB_STEP_SUMMARY"; fi
