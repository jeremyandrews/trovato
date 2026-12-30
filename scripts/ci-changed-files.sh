#!/usr/bin/env bash
#
# The files this change adds or changes against its merge base with `main`,
# one a line, for the time limits (scripts/ci-time-limits.sh), which hold a
# change's own tests closer than the others.
#
#   ./scripts/ci-changed-files.sh          the files
#   ./scripts/ci-changed-files.sh --base   the commit they are compared with
#
# Exits 1, with the reason on stderr, when it cannot tell. The base:
#
#   a pull request   the first parent of the merge commit CI checked out: the
#                    tip of `main` it was merged with, so the difference is
#                    the pull request's and never `main`'s;
#   a push to main,  the commit itself, which is on `main`: no file is
#   the schedule     changed, and every test is held as one nobody touched;
#   anything else    `git merge-base HEAD <main>`: a dispatched run on a
#                    branch, or a machine of one's own.
#
# CI checks out one commit, so what is missing is fetched, without files' contents,
# which the names do not need: a pull request's base alone, or for a dispatched
# run the commits. Git fetches what a later command reads. Bash 3.2 safe.
set -euo pipefail

cd "$(dirname "$0")/.."
say() { echo "ci-changed-files.sh: $*" >&2; }
have() { git cat-file -e "$1^{tree}" 2> /dev/null; }

only_base=""
case "${1:-}" in
  "") ;;
  --base) only_base=1 ;;
  *) echo "usage: $0 [--base]" >&2; exit 2 ;;
esac

head=$(git rev-parse --verify --quiet "HEAD^{commit}") || { say "no HEAD commit"; exit 1; }
if [ "${GITHUB_EVENT_NAME:-}" = pull_request ]; then
  # From the commit itself, which names its parents even in a checkout of one
  # commit, where `HEAD^1` does not resolve.
  parents=$(git cat-file commit "$head" | awk 'NF == 0 { exit } $1 == "parent" { print $2 }')
  [ "$(printf '%s\n' "$parents" | awk 'NF' | wc -l | tr -d ' ')" = 2 ] \
    || { say "HEAD is not the merge commit of a pull request"; exit 1; }
  base=$(printf '%s\n' "$parents" | awk 'NR == 1')
  have "$base" || git fetch --quiet --no-tags --depth=1 --filter=blob:none origin "$base" >&2 \
    || { say "cannot fetch the base $base"; exit 1; }
elif [ "${GITHUB_REF:-}" = refs/heads/main ]; then
  base=$head
else
  if [ "$(git rev-parse --is-shallow-repository)" = true ]; then
    git fetch --quiet --no-tags --filter=tree:0 --unshallow origin \
      "$head" "+refs/heads/main:refs/remotes/origin/main" >&2 \
      || { say "cannot fetch the history to find the merge base in"; exit 1; }
  fi
  base=$(git merge-base "$head" origin/main) || { say "no merge base with origin/main"; exit 1; }
fi
if [ -n "$only_base" ]; then echo "$base"; exit 0; fi
git -c core.quotePath=false diff --name-only --no-renames "$base" "$head" \
  || { say "cannot compare with the base $base"; exit 1; }
