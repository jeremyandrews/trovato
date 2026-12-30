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
# Modes are left out only on a JSON array from a job that succeeded, holding at
# least one name and only names of modes `npm test` runs. Anything else, `all`
# or an answer nobody can read, is every mode. Exits 1 when `npm test` names
# none.
#
# The parts are the fewest that keep each under 20 minutes on a slow runner
# (docs/admin/accessibility.md): one for two modes or fewer, two for more.
set -euo pipefail

[ $# = 2 ] || { echo "usage: ci-admin-a11y-modes.sh RULE CHANGES" >&2; exit 2; }
rule=$1 changes=$2
package="$(cd "$(dirname "$0")/.." && pwd)/tests/admin-a11y/package.json"
all=$(jq -c '[.scripts.test | scan("--project=([^ ]+)") | .[0]]' "$package")
[ "$all" != "[]" ] || { echo "::error::the test script of $package names no --project" >&2; exit 1; }

chosen=""
if [ "$changes" = success ] && [ "$rule" != all ]; then
  # Slurped, so that one value and no other, readable or not, is an answer.
  chosen=$(jq -ces --argjson all "$all" '
    select(length == 1) | .[0] | select(type == "array" and length > 0 and all(.[]; type == "string") and (. - $all) == [])
    | $all - ($all - .)' <<< "$rule" 2> /dev/null) || chosen=""
  if [ -z "$chosen" ]; then
    echo "::warning::the modes to check could not be read from the answer of the job Which checks this change needs; every mode is checked" >&2
  fi
fi
modes=${chosen:-$all}
echo "modes=$modes"
echo "left=$(jq -nc --argjson all "$all" --argjson modes "$modes" '$all - $modes')"
count=$(jq -n --argjson modes "$modes" 'if ($modes | length) > 2 then 2 else 1 end')
echo "count=$count"
echo "parts=$(jq -nc --argjson n "$count" '[range(1; $n + 1)]')"
