#!/usr/bin/env bash
# The result of the Theme accessibility checks as one job, `theme-a11y-all` in
# ci.yml: every part of every theme this run was to check passed, or the
# `changes` job said this pull request cannot change a theme and so nothing ran
# (crates/ci-tools, `changed_jobs`; docs/testing-ci.md, "What a pull request
# may skip").
#
#   ci-theme-a11y-result.sh RULE CHANGES THEMES KERNEL PARTS CHECKED
#
# RULE is the `themes` output of the `changes` job (`none`: skip; a JSON array:
# those themes; anything else: every theme), the next four are the results of
# `changes`, `theme-a11y-themes`, `a11y-kernel` and `theme-a11y`, and CHECKED is
# the `themes` output of `theme-a11y-themes`, the themes the parts ran on. A
# skip passes only when that job succeeded, said `none`, and both groups are
# `skipped`; the job summary then says so. The kernel is not asked in that
# case: it is built for the administration's checks, which answer for it. In
# every other case all three must have succeeded, and CHECKED must be the
# themes RULE asks for, worked out here again (ci-theme-a11y-themes.sh): a
# `changes` job that failed, whatever it had written, or was skipped, as on
# every event but a pull request, leaves out no theme. The job summary names
# the themes checked and those left to `main`. Exits 1 otherwise.
set -euo pipefail

[ $# = 6 ] || { echo "usage: ci-theme-a11y-result.sh RULE CHANGES THEMES KERNEL PARTS CHECKED" >&2; exit 2; }
rule=$1 changes=$2 themes=$3 kernel=$4 parts=$5 checked=$6
root=${THEMES_ROOT:-$(cd "$(dirname "$0")/.." && pwd)}
say() {
  echo "$1"
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then echo "$1" >> "$GITHUB_STEP_SUMMARY"; fi
}
echo "changes: $changes; themes: $themes, kernel: $kernel, parts: $parts"
if [ "$changes $rule" = "success none" ]; then
  if [ "$themes $parts" != "skipped skipped" ]; then
    echo "::error::the theme checks were to be skipped, but not every job agrees: themes $themes, parts $parts"
    exit 1
  fi
  say "The theme checks did not run: every file this pull request changes is on the list of paths that cannot change a theme (the job Which checks this change needs). They run in full on \`main\`."
  exit 0
fi
if [ "$themes $kernel $parts" != "success success success" ]; then
  echo "::error::a Theme accessibility job did not pass: themes $themes, kernel $kernel, parts $parts"
  exit 1
fi
answer=$("$(dirname "$0")/ci-theme-a11y-themes.sh" "$rule" "$changes" "$root")
wanted=$(sed -n 's/^themes=//p' <<< "$answer")
left=$(sed -n 's/^left=//p' <<< "$answer")
if [ "$checked" != "$wanted" ]; then
  echo "::error::the parts did not run on the themes this run was to check"
  exit 1
fi
# A theme's name is its directory's, which a pull request chooses.
list() { jq -r 'map(gsub("[^A-Za-z0-9_-]"; "?")) | join(", ")' <<< "$1"; }
if [ "$left" = "[]" ]; then
  say "Every theme was checked: $(list "$wanted")."
else
  say "Themes checked: $(list "$wanted"). Left to \`main\`, which checks every theme: $(list "$left")."
fi
