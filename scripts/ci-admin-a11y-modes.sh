#!/usr/bin/env bash
# The modes a run's Admin accessibility checks take, and in how many parts, for
# `admin-a11y-modes` in ci.yml, and again for `admin-a11y-all`, which holds that
# job to it (ci-admin-a11y-result.sh).
#
#   ci-admin-a11y-modes.sh RULE CHANGES
#
# RULE is the `admin_modes` output of the `changes` job (crates/ci-tools,
# `changed_jobs`) and CHANGES that job's result. Prints four lines: `modes=` and
# `left=`, the modes to check and those left to `main`, each a JSON array in the
# order `npm test` runs them; `count=`, the number of parts; and `parts=`, their
# numbers as a JSON array.
#
# Modes are left out only on a JSON array from a job that succeeded, holding
# only names of modes `npm test` runs, and both of the standing ones among them
# (STANDING_MODES in the rule, the one place that names them): many specs run in
# `light` alone. Anything else, `all`, an answer nobody can read or a rule whose
# standing modes cannot be read, is every mode. So is `none`, the answer that
# skips the checks: from a job that succeeded it skips this one too, so here it
# comes only from a job that then failed. Exits 1 when `npm test` names none.
#
# There are two parts, for two modes as for four. That keeps each under 20
# minutes on a slow runner (docs/admin/accessibility.md), and two modes in one
# part were often the last job a pull request waited for.
set -euo pipefail

[ $# = 2 ] || { echo "usage: ci-admin-a11y-modes.sh RULE CHANGES" >&2; exit 2; }
rule=$1 changes=$2
root=$(cd "$(dirname "$0")/.." && pwd)
package="$root/tests/admin-a11y/package.json"
all=$(jq -c '[.scripts.test | scan("--project=([^ ]+)") | .[0]]' "$package")
[ "$all" != "[]" ] || { echo "::error::the test script of $package names no --project" >&2; exit 1; }

standing=$(sed -n 's/^pub const STANDING_MODES: .* = \(\[.*\]\);$/\1/p' "$root/crates/ci-tools/src/changed_jobs.rs") || standing=""
chosen=""
if [ "$changes" = success ] && [ "$rule" != all ]; then
  # Slurped, so that one value and no other, readable or not, is an answer.
  chosen=$(jq -ces --argjson all "$all" --argjson standing "$standing" '
    select(length == 1) | .[0]
    | select(type == "array" and all(.[]; type == "string") and (. - $all) == [])
    | select(($standing | length) > 0 and ($standing - .) == [])
    | $all - ($all - .)' <<< "$rule" 2> /dev/null) || chosen=""
  if [ -z "$chosen" ]; then
    echo "::warning::the modes to check could not be read from the answer of the job Which checks this change needs; every mode is checked" >&2
  fi
fi
modes=${chosen:-$all}
echo "modes=$modes"
echo "left=$(jq -nc --argjson all "$all" --argjson modes "$modes" '$all - $modes')"
count=2
echo "count=$count"
echo "parts=$(jq -nc --argjson n "$count" '[range(1; $n + 1)]')"
