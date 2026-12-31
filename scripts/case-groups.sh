#!/usr/bin/env bash
#
# Runs groups of test cases beside each other. Sourced by
# scripts/ci-scripts-test.sh, which also tests it, and by
# scripts/ci-bash32-tests.sh. The caller has:
#
#   WORK    a temporary directory; finish removes it
#   FAILS   the count of failed cases so far
#   TIMES   a file to write each group's times to, or empty for none: a line
#           "<group> start <epoch seconds>", and "<group> <seconds>" at its end
#   fail    prints a failed case and adds one to FAILS
#
#   trap finish EXIT       # as soon as WORK exists
#   room 5                 # waits until fewer than five groups run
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
  [ -z "$TIMES" ] || echo "$1 start $(date +%s)" >> "$TIMES"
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
  done
  rm -rf "$WORK" || true
}

# slow_warning <seconds> <times file> [<epoch seconds now>]: a warning
# annotation that the tests have run that long, with the three groups that took
# or have taken the longest, by the file. Of groups with the same seconds, one
# still running comes first: it is the one to look at. It never fails: a job's
# own limit is what stops it. The line starts with a newline of its own, because
# it may come while another process prints and an annotation has to start its
# line.
slow_warning() {
  local slowest=""
  if [ -s "$2" ]; then
    slowest=$(awk -v now="${3:-$(date +%s)}" '
      $2 == "start" { start[$1] = $3; next }
      { took[$1] = $2 }
      END {
        for (g in took) print g, took[g]
        for (g in start) if (!(g in took)) print g, now - start[g], "running"
      }' "$2" | sort -k2,2rn -k3,3r | awk 'NR <= 3 { printf "%s%s %s s%s", s, $1, $2, (NF > 2 ? " (still running)" : ""); s = ", " }') || true
  fi
  printf '\n%s\n' "::warning title=The script tests are slow::They have run for $1 s and are not done. The slowest: ${slowest:-no group started}. Find what was added to them before raising the job's limit (docs/testing-ci.md, \"Scripts under macOS bash 3.2\")."
}

# slow_watch <seconds> <times file>: run in the background, it gives the
# slow_warning once this shell has run that long, while the tests go on. The
# caller ends it with stop_tree when they are done before that.
slow_watch() {
  if [ "$SECONDS" -lt "$1" ]; then sleep "$(($1 - SECONDS))"; fi
  slow_warning "$1" "$2"
}
