#!/usr/bin/env bash
# The result of the Theme accessibility checks as one job, `theme-a11y-all` in
# ci.yml: every part passed, or the `changes` job said this pull request
# cannot change a theme and so nothing ran (crates/ci-tools,
# `changed_jobs`; docs/testing-ci.md, "What a pull request may skip").
#
#   ci-theme-a11y-result.sh RULE CHANGES THEMES KERNEL PARTS
#
# RULE is the `themes` output of the `changes` job (`false`: skip), the rest
# are the results of `changes`, `theme-a11y-themes`, `a11y-kernel` and
# `theme-a11y`. A skip passes only when that job succeeded, said `false`, and
# both groups are `skipped`; the job summary then says so. The kernel is not
# asked in that case: it is built for the administration's checks, which
# answer for it. In every other case all three must have succeeded: a
# `changes` job that failed, whatever it had written, or was skipped, as on
# every event but a pull request, skips nothing. Exits 1 otherwise.
set -euo pipefail

[ $# = 5 ] || { echo "usage: ci-theme-a11y-result.sh RULE CHANGES THEMES KERNEL PARTS" >&2; exit 2; }
rule=$1 changes=$2 themes=$3 kernel=$4 parts=$5
echo "rule: ${rule:-none} ($changes); themes: $themes, kernel: $kernel, parts: $parts"
if [ "$changes $rule" = "success false" ]; then
  if [ "$themes $parts" != "skipped skipped" ]; then
    echo "::error::the theme checks were to be skipped, but not every job agrees: themes $themes, parts $parts"
    exit 1
  fi
  said="The theme checks did not run: every file this pull request changes is on the list of paths that cannot change a theme (the job Which checks this change needs). They run in full on \`main\`."
  echo "$said"
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then echo "$said" >> "$GITHUB_STEP_SUMMARY"; fi
  exit 0
fi
if [ "$themes $kernel $parts" != "success success success" ]; then
  echo "::error::a Theme accessibility job did not pass: themes $themes, kernel $kernel, parts $parts"
  exit 1
fi
