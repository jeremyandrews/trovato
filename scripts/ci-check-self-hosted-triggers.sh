#!/usr/bin/env bash
#
# No workflow that runs on `pull_request_target` may name the self hosted
# runner `ks-amd64`: fails on any workflow file that does both.
#
#   ./scripts/ci-check-self-hosted-triggers.sh               # .github/workflows
#   ./scripts/ci-check-self-hosted-triggers.sh <directory or file> ...
#
# A `pull_request_target` run takes its workflow from the base branch but is
# started by anyone who opens a pull request, a fork's included, with the
# repository's token, and is often written to check out the pull request's
# code. On the self hosted runner that code would run on a machine that
# keeps state between jobs (its cache slots). The runner's job started hook
# refuses that event, and this check keeps a workflow from asking for it in
# the first place: Build tests routes to `ks-amd64` from ci.yml
# (docs/testing-ci.md, "Build tests on the self hosted runner").
#
# Strict on purpose. `pull_request_target` counts anywhere outside a comment
# (a trigger key, a list item, a flow sequence, quoted or not), and
# `ks-amd64` counts anywhere at all, comments included: a workflow with that
# trigger has no reason to mention the runner.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
if [ "$#" -eq 0 ]; then
  set -- "$ROOT/.github/workflows"
fi

files=()
for arg in "$@"; do
  if [ -d "$arg" ]; then
    while IFS= read -r f; do files+=("$f"); done < <(find "$arg" -type f \( -name '*.yml' -o -name '*.yaml' \) | sort)
  elif [ -f "$arg" ]; then
    files+=("$arg")
  else
    echo "::error::no such workflow file or directory: $arg"
    exit 2
  fi
done
if [ "${#files[@]}" -eq 0 ]; then
  echo "::error::no workflow found in $*"
  exit 2
fi

bad=0
for file in "${files[@]}"; do
  # The first line outside a comment naming pull_request_target, and the
  # first line naming ks-amd64; 0 when there is none.
  read -r trigger runner < <(awk '
    {
      line = $0
      # A comment: a line that starts with #, or a # after a space.
      sub(/^[ \t]*#.*$/, "", line)
      sub(/[ \t]+#.*$/, "", line)
      if (!t && line ~ /pull_request_target/) t = FNR
      if (!r && $0 ~ /ks-amd64/) r = FNR
    }
    END { print t + 0, r + 0 }
  ' "$file")
  if [ "$trigger" -gt 0 ] && [ "$runner" -gt 0 ]; then
    echo "::error file=$file,line=$runner::this workflow runs on pull_request_target (line $trigger) and names the self hosted runner ks-amd64 (line $runner); a pull_request_target run can be started by anyone, so it must never reach that runner"
    bad=1
  fi
done

if [ "$bad" -eq 0 ]; then
  echo "no workflow both runs on pull_request_target and names ks-amd64, in ${#files[@]} workflow file(s)"
fi
exit "$bad"
