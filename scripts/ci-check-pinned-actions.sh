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
# A grant counts only in a `permissions:` mapping, so a script that prints one
# makes no workflow a writer. A token counts as minted by an action with
# `github-app-token` in its name, by any given an app's `private-key`, and by a
# call to `installations/<id>/access_tokens`.
#
# Strict on purpose: a `uses:` whose value is not on its own line fails, and in
# a workflow that can write, a script line that looks like a `uses:` counts.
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
    function uncomment(s) { sub(/^[ \t]*#.*$/, "", s); sub(/[ \t]+#.*$/, "", s); return s }
    # Whether s grants a write. The line before is read with it, for a value on
    # a line of its own.
    function grants(s) {
      return s ~ /(^|[ \t{,"\047])(contents|packages|id-token)["\047]?[ \t]*:[ \t]*([&!][^ \t]+[ \t]+)*["\047]?write/ || s ~ /(^|[ \t"\047])write-all/
    }
    {
      line = $0
      sub(/\r$/, "", line)
      match(line, /^[ \t]*/)
      indent = RLENGTH
      skip = line ~ /^[ \t]*(#.*)?$/

      # The value of a `uses:` that had none on its own line.
      if (pending && !skip) {
        if (tolower(line) ~ /github-app-token/) writer = 1
        pending = 0
      }
      # A key starts a line or a list item, or follows a { [ or comma. Nothing
      # is taken for a comment here: a # inside a quoted string is not one, and
      # what follows it may be a step.
      n = split(line, piece, /[[{,]/)
      for (i = 1; i <= n; i++) {
        if (piece[i] !~ /^[ \t]*(-[ \t]+)*["\047]?uses["\047]?[ \t]*:/) continue
        value = piece[i]
        sub(/^[^:]*:[ \t]*["\047]?/, "", value)
        sub(/[ \t}"\047].*$/, "", value)
        if (tolower(value) ~ /github-app-token/) writer = 1
        if (value == "" || value ~ /^[|>&!#]/) pending = 1
        if (!pinned(value)) found[++count] = FNR " " (value == "" ? "(no value on this line)" : value)
      }
      if (skip) next

      # Minting an app token without that action.
      if (line ~ /installations\/[^ ]*access_tokens/) writer = 1

      # The text of a block scalar (`run: |`) grants nothing.
      if (scalar && indent > scalar_indent) next
      scalar = 0
      if (line ~ /^[ \t]*(-[ \t]+)*["\047]?[A-Za-z0-9_.-]+["\047]?[ \t]*:[ \t]+([&!][^ \t]+[ \t]+)*[|>][-+0-9]*[ \t]*(#.*)?$/) {
        match(line, /^[ \t]*(-[ \t]+)*/)
        scalar = 1
        scalar_indent = RLENGTH
      }

      if (tolower(line) ~ /(^|[ \t{,"\047])((github[-_])?app(lication)?[-_])?private[-_]?key["\047]?[ \t]*:/) writer = 1

      # What `permissions: *name` may stand for.
      text = uncomment(line)
      if (grants(before " " text)) anywhere = 1
      before = text

      if (block && indent > block_indent) {
        if (grants(block_before " " text)) writer = 1
        block_before = text
        next
      }
      block = 0
      at = 0
      for (i = 1; i <= n; i++) {
        at += length(piece[i]) + 1
        if (flow) {
          value = piece[i]
          closed = sub(/}.*$/, "", value)
          if (grants(flow_before " " value)) writer = 1
          flow_before = value
          if (closed) flow = 0
          continue
        }
        if (piece[i] !~ /^[ \t]*(-[ \t]+)*["\047]?permissions["\047]?[ \t]*:/) continue
        value = piece[i]
        sub(/^[^:]*:/, "", value)
        value = uncomment(value)
        if (grants(value)) writer = 1
        if (value ~ /^[ \t]*\*/) alias = 1
        if (value !~ /^[ \t]*([&!][^ \t]+[ \t]*)*$/) continue
        if (substr(line, at, 1) == "{") {
          flow = 1
          flow_before = ""
        } else {
          match(line, /^[ \t]*(-[ \t]+)*/)
          block = 1
          block_indent = RLENGTH
          block_before = ""
        }
      }
    }
    END {
      if (!writer && !(alias && anywhere)) exit
      print "writer"
      for (i = 1; i <= count; i++) print found[i]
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
