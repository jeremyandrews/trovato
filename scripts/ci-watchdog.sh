#!/usr/bin/env bash
#
# Runs a long CI step and says, in the step's own log, where its time goes:
# when each test target starts and ends, a heartbeat with the machine's
# memory, swap, load and disk, and, as the job nears its limit, a dump of
# what is still running. Used by the Coverage job (B575f), whose shards were
# cancelled at the job limit with no log at all: when a job is cut by its
# `timeout-minutes`, the runner often never uploads the step's log, so the
# watchdog also stops the command shortly before the limit, which ends the
# step and lets the log (and the dump) reach the job page.
#
#   WATCHDOG_JOB_STARTED=<epoch s> WATCHDOG_JOB_LIMIT=<s> \
#     ./scripts/ci-watchdog.sh <command> [<arg>...]
#
#   WATCHDOG_JOB_STARTED  when the job started, in epoch seconds (default:
#                         now). The workflow records it in its first step,
#                         from the runner's worker process.
#   WATCHDOG_JOB_LIMIT    the job's `timeout-minutes`, in seconds. Unset or
#                         0: heartbeats and progress only, no dump, no stop.
#   WATCHDOG_HEARTBEAT    seconds between heartbeats (default 60).
#   WATCHDOG_DUMP_BEFORE  seconds before the limit to dump what runs (420).
#   WATCHDOG_STOP_BEFORE  seconds before the limit to dump again, stop the
#                         command and fail the step (210; 0 never stops).
#   WATCHDOG_DRAIN        seconds to wait, once the command exits, for a
#                         process it left behind to close its output (30).
#   WATCHDOG_LINE_LIMIT   seconds a line of the machine's state may take
#                         before it is cut short (15).
#   WATCHDOG_DUMP_LIMIT   seconds a dump may take before it is cut short (45).
#
# The command's exit status is the watchdog's, except that a stopped command
# exits 124 with an ::error:: naming what ran. Every line the command prints
# passes through unchanged; the watchdog's own lines start `[watchdog`.
#
# The watchdog must never be the thing that hangs or fails a shard: every
# probe it runs is bounded by `timeout` where the system has one, and every
# report (the machine's state at the start, the end and each heartbeat, and
# each dump) runs in a process group of its own that is killed outright when
# it overruns, so a probe that ignores TERM, or a system with no `timeout`,
# cannot hold back the stop or the step's end. Probes read only /proc, ps and df, and their
# failures are ignored. Bash 3.2 safe: scripts/ci-scripts-test.sh tests it on
# macOS too.
set -uo pipefail

if [ "$#" -eq 0 ]; then
  echo "usage: $0 <command> [<arg>...]" >&2
  exit 2
fi

NOW=$(date +%s)
STARTED="${WATCHDOG_JOB_STARTED:-$NOW}"
LIMIT="${WATCHDOG_JOB_LIMIT:-0}"
BEAT="${WATCHDOG_HEARTBEAT:-60}"
DUMP_BEFORE="${WATCHDOG_DUMP_BEFORE:-420}"
STOP_BEFORE="${WATCHDOG_STOP_BEFORE:-210}"
DRAIN="${WATCHDOG_DRAIN:-30}"
LINE_LIMIT="${WATCHDOG_LINE_LIMIT:-15}"
DUMP_LIMIT="${WATCHDOG_DUMP_LIMIT:-45}"
for v in "$STARTED" "$LIMIT" "$BEAT" "$DUMP_BEFORE" "$STOP_BEFORE" "$DRAIN" "$LINE_LIMIT" "$DUMP_LIMIT"; do
  case "$v" in
    '' | *[!0-9]*) echo "::error::ci-watchdog: every WATCHDOG_ setting is a whole number of seconds, not '$v'" >&2; exit 2 ;;
  esac
done
[ "$BEAT" -gt 0 ] || BEAT=60

STATE=$(mktemp -d "${TMPDIR:-/tmp}/ci-watchdog.XXXXXX")
# current: the target or phase running now; since: when it started.
echo "starting" > "$STATE/current"
echo "$NOW" > "$STATE/since"
: > "$STATE/log"

# bounded <command...>: at most 10 s, then KILL 2 s later if TERM did not
# end it, where `timeout` exists (Linux).
bounded() {
  if command -v timeout > /dev/null 2>&1; then timeout -k 2 10 "$@"; else "$@"; fi
}

# limited <seconds> <function> [<arg>...]: runs a report in a process group
# of its own and, if it is still running after <seconds>, kills the whole
# group with KILL and says so. What a killed report had printed stays.
limited() {
  local secs=$1 d n=0
  shift
  set -m
  "$@" &
  d=$!
  set +m
  while kill -0 "$d" 2> /dev/null && [ "$n" -lt "$secs" ]; do sleep 1; n=$((n + 1)); done
  if kill -0 "$d" 2> /dev/null; then
    kill -KILL -- "-$d" 2> /dev/null
    echo "[watchdog] ($1 took over $secs s and was cut short)"
  fi
  wait "$d" 2> /dev/null
  return 0
}

stamp() { # the job clock: +MMmSSs since the job started, and UTC time
  local now el
  now=$(date +%s)
  el=$((now - STARTED))
  [ "$el" -ge 0 ] || el=0
  printf '+%02dm%02ds %s' $((el / 60)) $((el % 60)) "$(date -u +%H:%M:%SZ)"
}

# tree <pid>: the pid and every process under it, one line each (pid,
# elapsed, RSS KiB, %cpu, command), from one `ps` of the whole machine: one
# probe however many processes there are, so a dump on a stalled runner
# costs one bounded call, not one per process.
tree() {
  bounded ps -eo pid=,ppid=,etime=,rss=,pcpu=,args= 2> /dev/null | awk -v root="$1" '
    { pid[NR] = $1; ppid[NR] = $2; line[NR] = $0 }
    END {
      want[root] = 1
      do { more = 0; for (i = 1; i <= NR; i++) if (!(pid[i] in want) && (ppid[i] in want)) { want[pid[i]] = 1; more = 1 } } while (more)
      for (i = 1; i <= NR; i++) if (pid[i] in want) { l = line[i]; sub(/^ *[0-9]+ +[0-9]+ +/, "", l); printf "%s %s\n", pid[i], substr(l, 1, 200) }
    }'
}

machine() { # one line: memory, swap, load, disk
  local avail="?" swap="?" load="?" disk="?"
  if [ -r /proc/meminfo ]; then
    avail=$(awk '/^MemAvailable:/ {printf "%d", $2 / 1024}' /proc/meminfo 2> /dev/null)
    swap=$(awk '/^SwapTotal:/ {t = $2} /^SwapFree:/ {f = $2} END {printf "%d", (t - f) / 1024}' /proc/meminfo 2> /dev/null)
  fi
  [ -r /proc/loadavg ] && load=$(cut -d' ' -f1-3 /proc/loadavg 2> /dev/null)
  disk=$(bounded df -Pk / 2> /dev/null | awk 'NR == 2 {printf "%d", $4 / 1048576}')
  printf 'mem available %s MiB, swap used %s MiB, load %s, disk free %s GiB' "${avail:-?}" "${swap:-?}" "${load:-?}" "${disk:-?}"
  # Pressure stall information: the share of the last 60 s in which some
  # task waited on the CPU, memory or the disk. Linux only.
  if [ -r /proc/pressure/io ]; then
    printf ', waiting (avg60) cpu %s%% mem %s%% io %s%%' \
      "$(awk '/^some/ {sub(/avg60=/, "", $3); print $3}' /proc/pressure/cpu 2> /dev/null)" \
      "$(awk '/^some/ {sub(/avg60=/, "", $3); print $3}' /proc/pressure/memory 2> /dev/null)" \
      "$(awk '/^some/ {sub(/avg60=/, "", $3); print $3}' /proc/pressure/io 2> /dev/null)"
  fi
  if [ -r /proc/meminfo ]; then
    printf ', dirty %s MiB' "$(awk '/^Dirty:/ {printf "%d", $2 / 1024}' /proc/meminfo 2> /dev/null)"
  fi
}

running() { # what runs now, with how long it has
  local cur since el
  cur=$(cat "$STATE/current" 2> /dev/null)
  since=$(cat "$STATE/since" 2> /dev/null)
  case "$since" in '' | *[!0-9]*) since=$(date +%s) ;; esac
  el=$(($(date +%s) - since))
  printf '%s (for %dm%02ds)' "${cur:-unknown}" $((el / 60)) $((el % 60))
}

dump() { # dump <pid> <why>
  echo "[watchdog $(stamp)] ===== $2 ====="
  echo "[watchdog] running: $(running)"
  echo "[watchdog] machine: $(machine)"
  echo "[watchdog] the command's processes (pid, elapsed, RSS KiB, %cpu, command):"
  tree "$1" | head -n 40 | sed 's/^/[watchdog]   /'
  echo "[watchdog] the largest processes on the machine:"
  bounded ps -eo pid=,rss=,pcpu=,comm= 2> /dev/null | sort -k2 -n -r | head -n 8 | cut -c1-200 | sed 's/^/[watchdog]   /'
  echo "[watchdog] tests libtest reported as running over 60 s:"
  tail -n 20 "$STATE/slow" 2> /dev/null | cut -c1-300 | sed 's/^/[watchdog]   /'
  echo "[watchdog] the command's last 40 lines:"
  tail -n 40 "$STATE/log" 2> /dev/null | cut -c1-300 | sed 's/^/[watchdog]   /'
  if [ -r /proc/meminfo ]; then
    echo "[watchdog] the kernel's last OOM messages, if any:"
    bounded sudo -n dmesg 2> /dev/null | grep -iE 'out of memory|oom-kill|killed process' | tail -n 5 | sed 's/^/[watchdog]   /'
  fi
  echo "[watchdog] ===== end of dump ====="
}

# stop <pgid> <pids>: TERM to the command's process group (it runs in one
# of its own, below), which takes in a process a test started and left
# behind, and to <pids>, every process under the command when the stop began,
# in case one made a group of its own; then, once they are gone or 10 s have
# passed, KILL to the same. The pids are taken before any signal, while the
# processes still hang under the command, and the KILL is sent whether or not
# the command itself ended on TERM.
stop() {
  local g=$1 pids=$2 p n=0 alive
  kill -TERM -- "-$g" 2> /dev/null
  for p in $pids; do kill -TERM "$p" 2> /dev/null; done
  while [ "$n" -lt 10 ]; do
    alive=0
    kill -0 -- "-$g" 2> /dev/null && alive=1
    for p in $pids; do kill -0 "$p" 2> /dev/null && alive=1; done
    [ "$alive" = 1 ] || return 0
    sleep 1
    n=$((n + 1))
  done
  kill -KILL -- "-$g" 2> /dev/null
  for p in $pids; do kill -KILL "$p" 2> /dev/null; done
  return 0
}

# low <now>: keeps the least memory available seen, sampled every 2 s, with
# when and during what, in $STATE/low; the last line of the run reports it.
low() {
  local avail swap least
  [ -r /proc/meminfo ] || return 0
  avail=$(awk '/^MemAvailable:/ {printf "%d", $2 / 1024}' /proc/meminfo 2> /dev/null)
  swap=$(awk '/^SwapTotal:/ {t = $2} /^SwapFree:/ {f = $2} END {printf "%d", (t - f) / 1024}' /proc/meminfo 2> /dev/null)
  case "$avail" in '' | *[!0-9]*) return 0 ;; esac
  least=$(cut -d' ' -f1 "$STATE/low" 2> /dev/null)
  case "$least" in '' | *[!0-9]*) least=999999999 ;; esac
  if [ "$avail" -lt "$least" ]; then
    echo "$avail ${swap:-?} $(stamp) $(running)" > "$STATE/low"
  fi
}

# machine_line <when>: the machine's state on a line of its own, so a probe
# that hangs costs only this line, never the line before it.
machine_line() { echo "[watchdog] machine $1: $(machine)"; }

monitor() { # monitor <pid>
  local pid=$1 next dumped=0 now pids
  next=$(($(date +%s) + BEAT))
  while kill -0 "$pid" 2> /dev/null; do
    sleep 2
    now=$(date +%s)
    low "$now"
    if [ "$LIMIT" -gt 0 ] && [ "$STOP_BEFORE" -gt 0 ] && [ "$now" -ge $((STARTED + LIMIT - STOP_BEFORE)) ]; then
      echo "::error::the watchdog stopped this step $STOP_BEFORE s before the job's ${LIMIT} s limit; still running: $(running)"
      echo stopped > "$STATE/stopped"
      limited "$DUMP_LIMIT" dump "$pid" "$STOP_BEFORE s before the job limit: stopping the command so its log is kept"
      pids=$(limited "$LINE_LIMIT" tree "$pid" | awk '$1 ~ /^[0-9]+$/ { print $1 }')
      stop "$pid" "$pids"
      return 0
    fi
    if [ "$dumped" = 0 ] && [ "$LIMIT" -gt 0 ] && [ "$now" -ge $((STARTED + LIMIT - DUMP_BEFORE)) ]; then
      limited "$DUMP_LIMIT" dump "$pid" "$DUMP_BEFORE s before the job limit"
      dumped=1
    fi
    if [ "$now" -ge "$next" ]; then
      echo "[watchdog $(stamp)] heartbeat: running $(running)"
      limited "$LINE_LIMIT" machine_line now
      next=$((now + BEAT))
    fi
  done
}

# The filter: passes every line through, keeps a copy for the dump, and
# notes each target's start and end. libtest's `Running` line starts a
# target and its `test result:` line ends it; cargo's `Compiling` and
# `Finished` lines are the build; nextest's `Starting` line its run; and a
# `ci-coverage-shard: <phase>` line from the shard script a phase. Colour
# codes are stripped for matching only.
mkfifo "$STATE/out"
STARTED="$STARTED" STATE="$STATE" awk '
  function now(   c, t) { c = "date +%s"; c | getline t; close(c); return t + 0 }
  function stamp(   t, el, c, u) {
    t = now(); el = t - ENVIRON["STARTED"]; if (el < 0) el = 0
    c = "date -u +%H:%M:%SZ"; c | getline u; close(c)
    return sprintf("+%02dm%02ds %s", int(el / 60), el % 60, u)
  }
  function set(what,   t) {
    t = now()
    print what > (ENVIRON["STATE"] "/current"); close(ENVIRON["STATE"] "/current")
    print t > (ENVIRON["STATE"] "/since"); close(ENVIRON["STATE"] "/since")
    started = t
  }
  { print; fflush(); print >> (ENVIRON["STATE"] "/log"); fflush(ENVIRON["STATE"] "/log"); line = $0; gsub(/\033\[[0-9;]*m/, "", line) }
  line ~ /has been running for over 60 seconds/ { print >> (ENVIRON["STATE"] "/slow"); fflush(ENVIRON["STATE"] "/slow") }
  line ~ /^ *Running / && match(line, /\([^)]*\)$/) {
    t = substr(line, RSTART + 1, RLENGTH - 2); sub(/.*\//, "", t); sub(/^ci_shard_bundle::/, "", t); sub(/-[0-9a-f]+$/, "", t)
    target = t; set("target " t)
    printf "[watchdog %s] start %s\n", stamp(), t; fflush(); next
  }
  line ~ /^test result:/ && target != "" {
    r = line; sub(/^test result: /, "", r); sub(/\..*$/, "", r)
    printf "[watchdog %s] end %s (%s, %ds)\n", stamp(), target, r, now() - started; fflush()
    target = ""; set("between targets"); next
  }
  line ~ /^ *Compiling / && !building { building = 1; set("build"); printf "[watchdog %s] build starts\n", stamp(); fflush(); next }
  line ~ /^ *Finished / && building { building = 0; set("after the build"); printf "[watchdog %s] build finished\n", stamp(); fflush(); next }
  line ~ /^ *Starting [0-9]+ tests? across/ { set("nextest run"); printf "[watchdog %s] nextest run starts\n", stamp(); fflush(); next }
  line ~ /^ci-coverage-shard: / { p = line; sub(/^ci-coverage-shard: /, "", p); set(p); printf "[watchdog %s] phase: %s\n", stamp(), p; fflush(); next }
' < "$STATE/out" &
FILTER=$!

echo "[watchdog $(stamp)] watching: $*; job limit ${LIMIT} s, heartbeat every ${BEAT} s"
limited "$LINE_LIMIT" machine_line "at the start"
# In a process group of its own (job control on for this one job), so a
# stop reaches every process the command started.
set -m
"$@" < /dev/null > "$STATE/out" 2>&1 &
CMD=$!
set +m
monitor "$CMD" &
MON=$!
wait "$CMD"
rc=$?
# A stopping monitor still has a KILL to send, to whatever under the command
# ignored TERM; its stop is bounded, so wait for it. Otherwise it only
# watches, and goes.
if [ -e "$STATE/stopped" ]; then
  wait "$MON" 2> /dev/null
else
  kill "$MON" 2> /dev/null
  wait "$MON" 2> /dev/null
fi
# The filter ends when the last writer closes the pipe. A process the
# command left behind can hold it open; the step must not wait on that.
waited=0
while kill -0 "$FILTER" 2> /dev/null && [ "$waited" -lt "$DRAIN" ]; do
  sleep 1
  waited=$((waited + 1))
done
if kill -0 "$FILTER" 2> /dev/null; then
  echo "[watchdog $(stamp)] a process the command started still holds its output open; not waiting for it"
  kill "$FILTER" 2> /dev/null
fi
wait "$FILTER" 2> /dev/null
if [ -e "$STATE/stopped" ]; then rc=124; fi
echo "[watchdog $(stamp)] the command exited $rc"
limited "$LINE_LIMIT" machine_line "at the end"
if [ -s "$STATE/low" ]; then
  read -r a sw rest < "$STATE/low"
  echo "[watchdog] least memory available: $a MiB (swap used $sw MiB) at $rest"
fi
rm -rf "$STATE"
exit "$rc"
