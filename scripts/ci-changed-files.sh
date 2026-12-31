#!/usr/bin/env bash
#
# The files this change adds or changes against its merge base with `main`,
# one a line, for the time limits (scripts/ci-time-limits.sh), which hold a
# change's own tests closer than the others.
#
#   ./scripts/ci-changed-files.sh                 the files
#   ./scripts/ci-changed-files.sh --base          the commit they are compared with
#   ./scripts/ci-changed-files.sh --show <path>   that file's content at that commit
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
# CI checks out one commit, so what is missing is fetched, without the files'
# contents, which the names do not need. It goes to an empty repository of its
# own: fetched into the checkout, git 2.56 repacks what it finds there and
# crashes on the objects a one commit checkout lacks. Bash 3.2 safe.
set -euo pipefail

cd "$(dirname "$0")/.."
say() { echo "ci-changed-files.sh: $*" >&2; }

mode=${1:-}
case "$mode $#" in
  " 0" | "--base 1" | "--show 2") ;;
  *) echo "usage: $0 [--base | --show <path>]" >&2; exit 2 ;;
esac

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
config=$(cd "$(git rev-parse --git-common-dir)" && pwd)/config

# fetched <name> <fetch arguments>: a new repository at $TMP/<name>, with the
# checkout's remote and credentials, that holds what was asked for.
fetched() {
  local repo="$TMP/$1"
  shift
  git init --quiet "$repo" && git -C "$repo" config include.path "$config" \
    && git -C "$repo" fetch --quiet --no-tags "$@" >&2
}

head=$(git rev-parse --verify --quiet "HEAD^{commit}") || { say "no HEAD commit"; exit 1; }
if [ "${GITHUB_EVENT_NAME:-}" = pull_request ]; then
  # From the commit itself, which names its parents even in a checkout of one
  # commit, where `HEAD^1` does not resolve.
  parents=$(git cat-file commit "$head" | awk 'NF == 0 { exit } $1 == "parent" { print $2 }')
  [ "$(printf '%s\n' "$parents" | awk 'NF' | wc -l | tr -d ' ')" = 2 ] \
    || { say "HEAD is not the merge commit of a pull request"; exit 1; }
  base=$(printf '%s\n' "$parents" | awk 'NR == 1')
elif [ "${GITHUB_REF:-}" = refs/heads/main ]; then
  base=$head
else
  commits=.
  if [ "$(git rev-parse --is-shallow-repository)" = true ]; then
    commits="$TMP/commits"
    fetched commits --filter=tree:0 origin "$head" "+refs/heads/main:refs/remotes/origin/main" \
      || { say "cannot fetch the history to find the merge base in"; exit 1; }
  fi
  base=$(git -C "$commits" merge-base "$head" origin/main) || { say "no merge base with origin/main"; exit 1; }
fi
if [ "$mode" = --base ]; then echo "$base"; exit 0; fi

at=.
if ! git cat-file -e "$base^{tree}" 2> /dev/null; then
  at="$TMP/base"
  fetched base --depth=1 --filter=blob:none origin "$base" || { say "cannot fetch the base $base"; exit 1; }
fi
if [ "$mode" = --show ]; then
  git -C "$at" show "$base:$2" || { say "cannot read $2 at the base $base"; exit 1; }
  exit 0
fi
# A path whose line is not the same on both sides was added, changed or removed.
{ git -c core.quotePath=false ls-tree -r "$head" && git -C "$at" -c core.quotePath=false ls-tree -r "$base"; } > "$TMP/both" \
  || { say "cannot compare with the base $base"; exit 1; }
LC_ALL=C sort "$TMP/both" | uniq -u | cut -f 2- | LC_ALL=C sort -u
