#!/usr/bin/env bash
# The modes the Admin accessibility checks were to run in, for `admin-a11y-all`
# in ci.yml, which has already failed if a part did not pass, or if the checks
# were to be skipped and a job ran or their kernel failed.
#
#   ci-admin-a11y-result.sh RULE CHANGES CHECKED
#
# RULE is the `admin_modes` output of the `changes` job, CHANGES that job's
# result and CHECKED the `modes` output of `admin-a11y-modes`, the modes the
# parts were given. Works the modes out again (ci-admin-a11y-modes.sh), writes
# them and the number of parts to $GITHUB_OUTPUT, which the parts' reports are
# then held to, and names in the job summary the modes to check and those left to
# `main`. A part may have failed before it opened a page, so that they were
# checked is only written as `checked` to $GITHUB_OUTPUT, for the job's last step
# to say once every part passed and its tests are counted. Exits 1 when CHECKED
# is not those modes.
#
# RULE `none` from a job that succeeded is the one skip (crates/ci-tools,
# `changed_jobs`; docs/testing-ci.md, "What a pull request may skip"): CHECKED
# must then be empty, `skip=true` tells the steps that count tests not to run,
# and `checked` says that nothing was checked, and why.
set -euo pipefail

[ $# = 3 ] || { echo "usage: ci-admin-a11y-result.sh RULE CHANGES CHECKED" >&2; exit 2; }
checked=$3
if [ "$2 $1" = "success none" ]; then
  if [ -n "$checked" ]; then
    echo "::error::the administration's checks were to be skipped, but parts were given modes"
    exit 1
  fi
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    echo "skip=true" >> "$GITHUB_OUTPUT"
    echo "checked=The administration's checks did not run: every file this pull request changes is on the list of paths that cannot change the administration (the job Which checks this change needs). They run in full on \`main\`." >> "$GITHUB_OUTPUT"
  fi
  exit 0
fi
answer=$("$(dirname "$0")/ci-admin-a11y-modes.sh" "$1" "$2")
if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "$answer" >> "$GITHUB_OUTPUT"; fi
wanted=$(sed -n 's/^modes=//p' <<< "$answer")
left=$(sed -n 's/^left=//p' <<< "$answer")
if [ "$checked" != "$wanted" ]; then
  echo "::error::the parts did not run in the modes this run was to check: $(jq -r 'join(", ")' <<< "$wanted")"
  exit 1
fi
list() { jq -r 'join(", ")' <<< "$1"; }
if [ "$left" = "[]" ]; then
  line="Modes to check: $(list "$wanted"), which is every mode."
else
  line="Modes to check: $(list "$wanted"). Left to \`main\`, which checks every mode: $(list "$left")."
fi
echo "$line"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then echo "$line" >> "$GITHUB_STEP_SUMMARY"; fi
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "checked=The administration was checked in these modes, and passed: $(list "$wanted")." >> "$GITHUB_OUTPUT"
fi
