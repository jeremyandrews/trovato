#!/usr/bin/env bash
# How many times a Test shard runs its integration tests on its database: once
# or twice (B575bx). For the Test job in ci.yml:
#
#   ci-test-passes.sh EVENT CHANGED_FILES
#
# EVENT is the workflow's event and CHANGED_FILES the number of files the pull
# request says it changes. Prints `passes=1` or `passes=2`, and writes it to
# $GITHUB_OUTPUT when set. One pass only when the rule in crates/ci-tools
# (`changed_jobs`) says in so many words that the change needs no second one;
# every other event, and every way of not getting that answer, is two.
#
# Each shard works this out for itself, from its own checkout (two commits
# deep, for the base), while it would only wait for Build tests. It is the
# answer the `changes` job gives as `second_pass`, but a shard that needed that
# job could not start before it had found a runner. CI_CHANGED_JOBS, when set,
# is the built binary (the tests' stand in).
set -euo pipefail

[ $# = 2 ] || { echo "usage: ci-test-passes.sh EVENT CHANGED_FILES" >&2; exit 2; }
passes=2
if [ "$1" = pull_request ]; then
  answer=""
  if [ -z "${CI_CHANGED_JOBS:-}" ]; then
    # shellcheck source=scripts/ci-tools-bin.sh
    . "$(dirname "$0")/ci-tools-bin.sh"
    ci_tools_build || true
  fi
  if [ -n "${CI_CHANGED_JOBS:-}" ]; then
    # Its own outputs and summary are the `changes` job's to write. This answer
    # alone: the others read the whole tree, which no shard needs.
    answer=$(env -u GITHUB_OUTPUT -u GITHUB_STEP_SUMMARY "$CI_CHANGED_JOBS" "$1" "$2" second_pass) || answer=""
  fi
  line=$(grep '^second_pass=' <<< "$answer" || true)
  echo "${line:-the rule gave no answer, so the tests run twice}"
  case "$line" in
    *$'\n'*) ;;
    "second_pass=false "*) passes=1 ;;
  esac
fi
echo "passes=$passes"
if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "passes=$passes" >> "$GITHUB_OUTPUT"; fi
