#!/usr/bin/env bash
#
# A workflow that can publish or write runs every outside action at a full
# commit SHA (B681), so a tag moved upstream changes nothing here until a
# pull request moves the pin. docs/RELEASING.md says how to move one.
#
#   ./scripts/ci-check-pinned-actions.sh               # .github/workflows
#   ./scripts/ci-check-pinned-actions.sh <directory or file> ...
#
# It checks a workflow that, at its top level or in any job, grants
# `contents`, `packages` or `id-token` write (or `write-all`), or that mints a
# GitHub App token. In one, every `uses:` must name a 40 character commit SHA,
# and a `docker://` one a sha256 digest; the jobs that can only read are held
# to it too. A local `./` reference passes, and what it runs is not followed.
# Every other workflow passes, whatever it uses: pinning
# taiki-e/install-action in one would freeze the tools it installs.
#
# Strict on purpose: a `uses:` whose value is not on its own line fails, and a
# line inside a `run:` script that looks like a grant or a `uses:` counts.
# Bash 3.2 safe, and no awk interval expressions, which older mawk lacks.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
if [ "$#" -eq 0 ]; then
  set -- "$ROOT/.github/workflows"
fi

files=()
for arg in "$@"; do
  if [ -d "$arg" ]; then
    while IFS= read -r f; do files+=("$f"); done < <(find "$arg" -type f \( -name '*.yml' -o -name '*.yaml' \) | sort)
  elif [ -f "$arg" ] && [ -r "$arg" ]; then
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
writers=0
for file in "${files[@]}"; do
  # "writer" when the workflow can write, then "<line> <value>" for each
  # `uses:` in it that is not pinned. An awk that fails ends the script.
  report=$(awk '
    function hex(s, n) { return length(s) == n && s ~ /^[0-9a-f]+$/ }
    function pinned(v,  at) {
      if (v ~ /^\.\//) return 1
      if (!match(v, /@[^@]*$/)) return 0
      at = substr(v, RSTART + 1)
      if (v ~ /^docker:\/\//) return at ~ /^sha256:/ && hex(substr(at, 8), 64)
      return hex(at, 40)
    }
    {
      line = $0
      sub(/\r$/, "", line)
      # A comment: a line that starts with #, or a # after a space.
      sub(/^[ \t]*#.*$/, "", line)
      sub(/[ \t]+#.*$/, "", line)
      if (line ~ /(^|[ \t{,"\047])(contents|packages|id-token)["\047]?[ \t]*:[^,}]*write/) writer = 1
      if (line ~ /permissions["\047]?[ \t]*:[^,}]*write-all/) writer = 1
      # A key at the start of the line or of a list item, or in a { } mapping.
      while (match(line, /(^[ \t]*(-[ \t]+)*|[{,][ \t]*)["\047]?uses["\047]?[ \t]*:/)) {
        line = substr(line, RSTART + RLENGTH)
        value = line
        sub(/^[ \t]*["\047]?/, "", value)
        sub(/[ \t,}"\047].*$/, "", value)
        if (tolower(value) ~ /github-app-token/) writer = 1
        if (!pinned(value)) found[++n] = FNR " " (value == "" ? "(no value on this line)" : value)
      }
    }
    END {
      if (!writer) exit
      print "writer"
      for (i = 1; i <= n; i++) print found[i]
    }
  ' "$file")
  [ -n "$report" ] || continue
  writers=$((writers + 1))
  while read -r line value; do
    [ "$line" != writer ] || continue
    echo "::error file=${file#"$ROOT"/},line=$line::${file#"$ROOT"/}:$line: $value is not pinned to a full commit SHA (docker://: a sha256 digest), in a workflow that can publish or write; see docs/RELEASING.md, \"Moving an action's pin\""
    bad=1
  done <<< "$report"
done

if [ "$bad" -eq 0 ]; then
  echo "every outside action is pinned in the $writers workflow(s) that can publish or write, of ${#files[@]} read"
fi
exit "$bad"
