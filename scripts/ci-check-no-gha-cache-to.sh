#!/usr/bin/env bash
#
# No workflow may export a BuildKit layer cache to the GitHub Actions cache:
# fails on any `cache-to` whose value names `type=gha`, written inline,
# quoted or not, or as a `|` or `>` block of one or more lines.
#
#   ./scripts/ci-check-no-gha-cache-to.sh               # .github/workflows
#   ./scripts/ci-check-no-gha-cache-to.sh <directory or file> ...
#
# The repository's Actions cache holds 10 GB and is shared with CI's Rust
# caches. Docker Publish's `type=gha,mode=max` export, one per platform, took
# about 5.46 GB of it, so main's Rust caches were evicted and Test shards
# started cold (B421). A layer cache belongs in the registry
# (`type=registry`), which Docker Publish already pushes to.
#
# A `type=gha` counts only as the exporter's own `type` attribute: at the
# start of the value or after a comma, a space, a quote or a `{`. So
# `type=local,dest=/tmp/type=gha` or a registry tag ending in `type=gha` is
# not one. The key is found at the start of a line, after a list item's `- `,
# or inside a flow mapping such as `with: {cache-to: type=gha}`.
#
# One gha cache is let through: the Cluster job's `cluster-cook` scope, in
# ci.yml and nowhere else. It holds the Dockerfile's `cook` stage alone, for
# one platform, and only pushes to main write it; every pull request reads it
# without a registry login. Moving it is its own change. The scan names it
# whenever it passes it. Any other gha export fails, including that scope in
# any other workflow.
set -euo pipefail

# <workflow file name>:<scope>
ALLOWED=(ci.yml:cluster-cook)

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
allowed_seen=0
for file in "${files[@]}"; do
  # Print `bad:<line>:<text>` or `allowed:<line>:<text>` for every line of a
  # cache-to value that names type=gha. A block value (`|`, `>` or nothing
  # after the colon) runs on while lines are indented deeper than the key.
  name=$(basename "$file")
  scopes=""
  for a in "${ALLOWED[@]}"; do
    [ "${a%%:*}" = "$name" ] && scopes="$scopes ${a#*:}"
  done
  while IFS= read -r line; do
    kind=${line%%:*}
    rest=${line#*:}
    if [ "$kind" = bad ]; then
      echo "::error file=$file,line=${rest%%:*}::cache-to uses type=gha; the Actions cache is 10 GB and shared with CI's Rust caches, so export the layer cache to the registry (type=registry) instead"
      echo "    $file:$rest"
      bad=1
    elif [ "$kind" = allowed ]; then
      echo "allowed: $file:$rest (a named exception in $(basename "$0"))"
      allowed_seen=$((allowed_seen + 1))
    fi
  done < <(awk -v scopes="$scopes" -v q="'" '
    BEGIN {
      d = "[ \t,\"" q "{]"
      e = "[ \t,\"" q "}]"
      gha = "(^|" d ")type=gha(" e "|$)"
      key = "[\"" q "]?cache-to[\"" q "]?[ \t]*:"
      n = split(scopes, allow, " ")
    }
    function indent(s) { match(s, /^[ \t]*/); return RLENGTH }
    function report(s, text,    i) {
      if (s !~ gha) return
      for (i = 1; i <= n; i++)
        if (s ~ ("scope=" allow[i] e) || s ~ ("scope=" allow[i] "$")) { print "allowed:" FNR ":" text; return }
      print "bad:" FNR ":" text
    }
    /^[ \t]*#/ { next }
    inblock {
      if ($0 ~ /^[ \t]*$/) next
      if (indent($0) > keyindent) { report($0, $0); next }
      inblock = 0
    }
    {
      line = $0
      sub(/[ \t]+#.*$/, "", line)
      if (match(line, "^[ \t]*(- )?" key)) {
        value = substr(line, RSTART + RLENGTH)
        report(value, $0)
        if (value ~ /^[ \t]*[|>][-+0-9]*[ \t]*$/ || value ~ /^[ \t]*$/) { keyindent = indent($0); inblock = 1 }
      } else if (match(line, "[{,][ \t]*" key)) {
        # A flow mapping: the value ends at the next key or the closing brace.
        value = substr(line, RSTART + RLENGTH)
        if (match(value, ",[ \t]*[\"" q "]?[A-Za-z_-]+[\"" q "]?[ \t]*:")) value = substr(value, 1, RSTART - 1)
        report(value, $0)
      }
    }
  ' "$file")
done

if [ "$bad" -eq 0 ]; then
  if [ "$allowed_seen" -gt 0 ]; then
    echo "no cache-to uses type=gha in ${#files[@]} workflow file(s) beyond the $allowed_seen named exception(s) above"
  else
    echo "no cache-to uses type=gha in ${#files[@]} workflow file(s)"
  fi
fi
exit "$bad"
