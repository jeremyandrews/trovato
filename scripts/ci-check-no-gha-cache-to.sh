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
# One gha cache is let through, by its scope: the Cluster job's
# `cluster-cook` in ci.yml. It holds the Dockerfile's `cook` stage alone, for
# one platform, and only pushes to main write it; every pull request reads it
# without a registry login. Moving it is its own change. Any other gha
# export, or a new scope, fails.
set -euo pipefail

ALLOWED_SCOPES=(cluster-cook)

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
  # Print `line:text` for every line of a cache-to value that names type=gha.
  # A block value runs on while lines are indented deeper than the key.
  hits=$(awk -v allowed="${ALLOWED_SCOPES[*]}" '
    function indent(s) { match(s, /^[ \t]*/); return RLENGTH }
    # A gha export is a hit unless its scope is one of the allowed ones.
    function hit(s,    n, i, a) {
      if (s !~ /type=gha/) return 0
      n = split(allowed, a, " ")
      for (i = 1; i <= n; i++)
        if (s ~ ("scope=" a[i] "([,\"\x27 \t]|$)")) return 0
      return 1
    }
    /^[ \t]*#/ { next }
    inblock {
      if ($0 ~ /^[ \t]*$/) next
      if (indent($0) > keyindent) {
        if (hit($0)) print FNR ":" $0
        next
      }
      inblock = 0
    }
    /^[ \t]*(- )?["\x27]?cache-to["\x27]?[ \t]*:/ {
      keyindent = indent($0)
      value = $0
      sub(/^[^:]*:/, "", value)
      sub(/[ \t]+#.*$/, "", value)
      if (hit(value)) print FNR ":" $0
      if (value ~ /^[ \t]*[|>][-+0-9]*[ \t]*$/ || value ~ /^[ \t]*$/) inblock = 1
    }
  ' "$file")
  if [ -n "$hits" ]; then
    while IFS= read -r hit; do
      echo "::error file=$file,line=${hit%%:*}::cache-to uses type=gha; the Actions cache is 10 GB and shared with CI's Rust caches, so export the layer cache to the registry (type=registry) instead"
      echo "    $file:$hit"
    done <<< "$hits"
    bad=1
  fi
done

if [ "$bad" -eq 0 ]; then
  echo "no cache-to uses type=gha in ${#files[@]} workflow file(s)"
fi
exit "$bad"
