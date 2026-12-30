#!/usr/bin/env bash
#
# The test scripts of the macOS job "Scripts under macOS bash 3.2", each under
# the stock /bin/bash, 3.2, which is also first on PATH, so that `env bash` in
# the shebang of every script they start finds it and not a newer one. The Unit
# tests job runs the same scripts under Linux's bash 5; ci-scripts-test.sh
# checks that the two lists match.
#
#   ./scripts/ci-bash32-tests.sh
#
# ci-scripts-test.sh, by far the longest, runs beside the other four, which run
# one after another (B575ca). Its output comes as it goes, theirs whole after
# it. One that fails fails the run, after all have run. If they are not done
# after 200 s, a warning annotation names the slowest groups of cases then, while
# the tests go on, so it is there before the job's limit cancels them.
#
# Bash 3.2 safe, and refuses any other.
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=scripts/case-groups.sh
. scripts/case-groups.sh
WORK=$(mktemp -d)
STEP_TIMES=$(mktemp)
FAILS=0
# The groups of ci-scripts-test.sh and each other script are what is timed,
# not this script's one group.
TIMES=""
MAIN=""
WATCH=""
finish_all() {
  end_watch
  # Its own trap ends the groups it runs and says how far they were.
  if [ -n "$MAIN" ]; then kill -TERM "$MAIN" 2> /dev/null || true; wait "$MAIN" 2> /dev/null || true; fi
  finish
  rm -f "$STEP_TIMES"
}
end_watch() {
  [ -n "$WATCH" ] || return 0
  stop_tree "$WATCH"
  { wait "$WATCH" || true; } 2> /dev/null
  WATCH=""
}
trap finish_all EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }

mkdir "$WORK/bin"
ln -s /bin/bash "$WORK/bin/bash"
export PATH="$WORK/bin:$PATH"
bash -c 'case "$BASH_VERSION" in (3.2.*) ;; (*) echo "bash on PATH is $BASH_VERSION, not 3.2" >&2; exit 1 ;; esac'

other_scripts_cases() {
  local script start
  for script in ci-time-budgets-test.sh ci-flake-hunt-test.sh ci-lean-install-test.sh attribution-check-test.sh; do
    start=$SECONDS
    echo "$script start $(date +%s)" >> "$STEP_TIMES"
    /bin/bash "scripts/$script" || fail "$script failed"
    echo "$script $((SECONDS - start))" >> "$STEP_TIMES"
  done
}

# On a runner without the pinned toolchain the first cargo command installs it.
# Nothing may run beside that: with the other scripts starting processes the
# whole macOS runner froze, log and all, in 4 jobs of 33 (B575ca).
cargo --version > /dev/null

slow_watch 200 "$STEP_TIMES" & WATCH=$!

in_background other_scripts
/bin/bash scripts/ci-scripts-test.sh "$STEP_TIMES" & MAIN=$!
wait "$MAIN" || fail "ci-scripts-test.sh failed"
MAIN=""
collect
end_watch

echo
# shellcheck disable=SC2031 # the subshell of a group counts its own
echo "the test scripts took $SECONDS s; each group's own seconds, the slowest first:"
awk '$2 != "start"' "$STEP_TIMES" | sort -k2,2 -rn | sed 's/^/  /'
if [ "$FAILS" -ne 0 ]; then
  echo "$FAILS of the test scripts failed"
  exit 1
fi
