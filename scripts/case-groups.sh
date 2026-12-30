#!/usr/bin/env bash
#
# Runs groups of test cases beside each other. Sourced by
# scripts/ci-scripts-test.sh, which also tests it, and by
# scripts/ci-bash32-tests.sh. The caller has:
#
#   WORK    a temporary directory; finish removes it
#   FAILS   the count of failed cases so far
#   TIMES   a file to add each group's name and seconds to, or empty for none
#   fail    prints a failed case and adds one to FAILS
#
#   trap finish EXIT       # as soon as WORK exists
#   room 4                 # waits until fewer than four groups run
#   in_background recipe   # runs recipe_cases beside what follows
#   collect                # waits for the rest, printing each as it ends
#
# Bash 3.2 safe.
# shellcheck disable=SC2034 # FAILS is the caller's

# The groups still to be reported, " <group>:<pid>" each.
BACKGROUND=""

# in_background <group>: starts <group>_cases with a $WORK of its own, so no
# group reads another's files. The count of its failures is its last act, so a
# group that stopped part way leaves none and fails the run.
in_background() {
  mkdir "$WORK/$1.group"
  echo "$SECONDS" > "$WORK/$1.start"
  (
    WORK="$WORK/$1.group" FAILS=0 SECONDS=0
    "$1_cases"
    echo "$FAILS $SECONDS" > "$WORK.done"
  ) > "$WORK/$1.log" 2>&1 &
  BACKGROUND="$BACKGROUND $1:$!"
}

# report_ended: for each group that has ended, prints its output whole and adds
# up its failures. One still running holds back no other's output.
report_ended() {
  local entry name failed took
  for entry in $BACKGROUND; do
    if kill -0 "${entry##*:}" 2> /dev/null; then continue; fi
    name=${entry%%:*}
    wait "${entry##*:}" || true
    BACKGROUND=${BACKGROUND/ $entry/}
    cat "$WORK/$name.log"
    if [ -s "$WORK/$name.group.done" ]; then
      read -r failed took < "$WORK/$name.group.done"
      FAILS=$((FAILS + failed))
      echo "     ($name cases: $took s, beside the others)"
      [ -z "$TIMES" ] || echo "$name $took" >> "$TIMES"
    else
      fail "$name cases: the group stopped before its last case"
    fi
  done
}

# room <n>: waits until fewer than <n> groups run, reporting those that end.
room() {
  local entry running
  while :; do
    report_ended
    running=0
    for entry in $BACKGROUND; do running=$((running + 1)); done
    [ "$running" -ge "$1" ] || return 0
    sleep 0.2
  done
}

# collect: reports every group, in the order they end. It names the ones it
# waits for, so the log of a run that hangs says which group did.
collect() {
  local said=""
  while :; do
    report_ended
    [ -n "$BACKGROUND" ] || return 0
    if [ "$said" != "$BACKGROUND" ]; then
      said=$BACKGROUND
      echo "     (waiting for:$(printf '%s' "$BACKGROUND" | sed 's/:[0-9]*//g'))"
    fi
    sleep 1
  done
}

# process_tree <pid>: the pid and every process under it.
process_tree() {
  ps -eo pid=,ppid= | awk -v root="$1" '
    { pid[NR] = $1; parent[NR] = $2 }
    END {
      want[root] = 1
      do { more = 0; for (i = 1; i <= NR; i++) if (!(pid[i] in want) && (parent[i] in want)) { want[pid[i]] = 1; more = 1 } } while (more)
      for (i = 1; i <= NR; i++) if (pid[i] in want) printf "%s ", pid[i]
    }'
}

# stop_tree <pid>: kills it and every process under it. Each is stopped first,
# until a look finds no new one: a killed parent's children would hang under
# init, out of reach, and a running one could start more.
stop_tree() {
  local tree="" before="-"
  while [ "$tree" != "$before" ]; do
    before=$tree
    tree=$(process_tree "$1")
    # shellcheck disable=SC2086 # a list of pids
    [ -z "$tree" ] || kill -STOP $tree 2> /dev/null || true
  done
  # shellcheck disable=SC2086 # a list of pids
  [ -z "$tree" ] || kill -KILL $tree 2> /dev/null || true
}

# finish: however the run ends, stops the groups still running, with all they
# started, and removes WORK after them. A group whose cases leave a process
# outside its tree defines <group>_stopped <its directory> to end that too. If
# the rest stopped at an error, what the group had printed is shown.
finish() {
  local entry name
  for entry in $BACKGROUND; do
    name=${entry%%:*}
    stop_tree "${entry##*:}"
    { wait "${entry##*:}" || true; } 2> /dev/null
    if type "${name}_stopped" > /dev/null 2>&1; then "${name}_stopped" "$WORK/$name.group" || true; fi
    echo "stopped before the $name cases ended; their output so far:"
    cat "$WORK/$name.log"
    [ -z "$TIMES" ] || echo "$name $((SECONDS - $(cat "$WORK/$name.start"))) cut short" >> "$TIMES"
  done
  rm -rf "$WORK" || true
}

# slow_warning <seconds taken> <seconds wanted> <times file>: past the seconds
# wanted, a warning annotation with the three slowest groups in the file. It
# never fails: a job's own limit is what stops it.
slow_warning() {
  local slowest=""
  [ "$1" -gt "$2" ] || return 0
  if [ -s "$3" ]; then
    slowest=$(sort -k2,2 -rn "$3" | awk 'NR <= 3 { printf "%s%s %s s%s", s, $1, $2, (NF > 2 ? " (cut short)" : ""); s = ", " }') || true
  fi
  echo "::warning title=The script tests are slow::They took $1 s, over the $2 s they should stay inside. The slowest: ${slowest:-no group ended}. Find what was added to them before raising the job's limit (docs/testing-ci.md, \"Scripts under macOS bash 3.2\")."
}
