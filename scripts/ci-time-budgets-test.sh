#!/usr/bin/env bash
#
# The time budget gates (scripts/ci-time-budgets.sh, scripts/ci-slow-tests.sh)
# against timings CI recorded, not made up ones: each case under
# scripts/ci-time-budgets-test/ is one commit that CI measured twice (attempts
# a1 and a2 of one run), with that commit's .config/ci-budgets.txt and
# slow-tests.txt and its weights plus the scale column B575a measured. The
# shard timings were rebuilt from the job logs of each attempt, which give the
# same files as the artifact (docs/design/ci-flakes-2026-12/gate-inputs.md).
#
# Two properties, for every gate:
#
#   (a) the two measurements of one commit get one verdict. Each case is a
#       pair the gate split before B575a, one attempt red and the other
#       green, with nothing changed between them but the runner;
#   (b) a change that does cost time still fails: a tenth added to the suite,
#       a target doubled, a slow new test.
#
# Run from CI (the Test job's first shard) and from scripts/pre-commit-check.sh.
# It builds nothing and needs no database; it takes a few seconds.
#
#   ./scripts/ci-time-budgets-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
FIX="$ROOT/scripts/ci-time-budgets-test"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
FAILS=0
pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }

# gate <case> <gate> <args...>: run a gate with the case's configuration; 0
# when it passes, nonzero when it does not. Its output is kept in $WORK/out.
gate() {
  local c=$1 g=$2; shift 2
  local rc=0
  if [ "$g" = slow ]; then
    BUDGETS="$FIX/$c/budgets.txt" WEIGHTS="$FIX/$c/weights.txt" ALLOW="$FIX/$c/slow-tests.txt" \
      "$ROOT/scripts/ci-slow-tests.sh" "$@" > "$WORK/out" 2>&1 || rc=1
  else
    BUDGETS="$FIX/$c/budgets.txt" WEIGHTS="$FIX/$c/weights.txt" ALLOW="$FIX/$c/slow-tests.txt" \
      "$ROOT/scripts/ci-time-budgets.sh" "$g" "$@" > "$WORK/out" 2>&1 || rc=1
  fi
  return $rc
}
# verdict <case> <gate> <args...>: pass; fail, when the gate failed on a
# budget (an `::error::` line saying what went over); or error, when it
# stopped for any other reason (a report it could not read, a malformed
# line, a usage error), which is neither verdict, so a gate that cannot run
# never counts as one that caught a slowdown or agreed with itself.
verdict() {
  if gate "$@"; then echo pass
  elif grep -Eq '::error::.*( over | times off)' "$WORK/out"; then echo fail
  else echo error
  fi
}

# same <name> <verdict a1> <verdict a2>: (a).
same() {
  if [ "$2" = "$3" ] && [ "$2" != error ]; then pass "$1: one verdict for both attempts ($2)"; else fail "$1: attempt 1 $2, attempt 2 $3"; sed 's/^/     /' "$WORK/out" | tail -5; fi
}
# fails <name> <verdict>: (b).
fails() {
  if [ "$2" = fail ]; then pass "$1: fails"; else fail "$1: $2"; sed 's/^/     /' "$WORK/out" | tail -15; fi
}

# copy <case> <attempt> <dir>: a writable copy of one attempt's shards.
copy() { rm -rf "$3"; mkdir -p "$3"; cp -R "$FIX/$1/$2/." "$3/"; }

# add_target <shard dir> <target> <fraction>: a new target taking <fraction>
# of the shard's measured test time in each pass, as a pull request adding
# test files adds it.
add_target() {
  local d=$1 t=$2 f=$3 p s
  for p in 1 2; do
    s=$(awk -v f="$f" '{ s += $NF } END { printf "%.3f", s * f }' "$d/pass-$p.txt")
    echo "$t $s" >> "$d/pass-$p.txt"
    # and the pass took that much longer
    awk -v s="$s" '{ printf "%d\n", $1 + s + 0.5 }' "$d/pass-$p.time" > "$d/x" && mv "$d/x" "$d/pass-$p.time"
  done
}
# times <file> <target> <factor>: one target's lines multiplied.
times() {
  awk -v t="$2" -v f="$3" '$1 == t { $NF = sprintf("%.3f", $NF * f) } { print }' "$1" > "$1.new" && mv "$1.new" "$1"
}

# ── Suite time ratchet ─────────────────────────────────────────────────────
# Run 48426778703 (2026-12-09, commit 5f19d4b9): attempt 1 measured 3214 s of
# normalized test time against a ceiling of 3202 s and failed, attempt 2 3102
# s and passed. Its shard 3 drew a runner of index 0.68 on attempt 1, where
# the targets that wait on their own timers read half again too high.
C=suite-48426778703
v1=$(verdict $C suite "$FIX/$C"/a1/shard-{1,2,3,4})
v2=$(verdict $C suite "$FIX/$C"/a2/shard-{1,2,3,4})
same "suite: run 48426778703" "$v1" "$v2"
for a in a1 a2; do
  copy $C $a "$WORK/s"
  for n in 1 2 3 4; do add_target "$WORK/s/shard-$n" trovato-kernel::zz_new_test 0.10; done
  fails "suite: $a with a tenth of the suite added as a new target in every shard" "$(verdict $C suite "$WORK"/s/shard-{1,2,3,4})"
  copy $C $a "$WORK/s"
  add_target "$WORK/s/shard-1" trovato-kernel::zz_new_test 0.40
  fails "suite: $a with a tenth of the suite added as one new target" "$(verdict $C suite "$WORK"/s/shard-{1,2,3,4})"
  # A tenth more on the shards' ten slowest targets that move with the runner:
  # code that got slower, not a new file.
  copy $C $a "$WORK/s"
  for n in 1 2 3 4; do
    d="$WORK/s/shard-$n"
    tot=$(awk '{ s += $NF } END { print s }' "$d/pass-1.txt" "$d/pass-2.txt")
    awk '$NF ~ /^[0-9.]+$/ && NF == 2 && !/^#/' "$FIX/$C/weights.txt" | awk '{ print $1 }' > "$WORK/scale1"
    top=$(awk 'NR == FNR { ok[$1] = 1; next } ($1 in ok) { s[$1] += $NF } END { for (k in s) print s[k], k }' "$WORK/scale1" "$d/pass-1.txt" "$d/pass-2.txt" | sort -rn | head -10)
    sum=$(printf '%s\n' "$top" | awk '{ s += $1 } END { print s }')
    f=$(awk -v t="$tot" -v s="$sum" 'BEGIN { printf "%.4f", 1 + 0.10 * t / s }')
    for t in $(printf '%s\n' "$top" | awk '{ print $2 }'); do times "$d/pass-1.txt" "$t" "$f"; times "$d/pass-2.txt" "$t" "$f"; done
  done
  fails "suite: $a with its ten slowest targets a shard made a tenth of the suite slower" "$(verdict $C suite "$WORK"/s/shard-{1,2,3,4})"
done

# ── Shard time budget ──────────────────────────────────────────────────────
# Run 47707548921 (2026-12-06, commit 70b55c73, before B488's bundle, so
# about 350 s of each first pass is building): shard 3 took 1044 s of wall
# time on a runner of index 0.75 and passed, then 1256 s on one of 1.11 and
# failed its 1200 s; shard 4 1305 s on one of 0.98, failing its 1300 s, then
# 1082 s on one of 0.91. The commit predates the `index_min` line; its
# budgets carry today's 5.
C=shard-47707548921
for n in 3 4; do
  v1=$(verdict $C shard "$FIX/$C/a1/shard-$n" $n)
  v2=$(verdict $C shard "$FIX/$C/a2/shard-$n" $n)
  same "shard: run 47707548921, shard $n" "$v1" "$v2"
  for a in a1 a2; do
    # A new target of 15% of the budget a pass: six minutes of new tests.
    copy $C $a "$WORK/s"
    d="$WORK/s/shard-$n"
    lim=$(awk -v k="shard$n" '{ sub(/#.*/, "") } $1 == k || ($1 == "shard" && !f) { v = $2; if ($1 == k) f = 1 } END { print v }' "$FIX/$C/budgets.txt")
    for p in 1 2; do
      echo "trovato-kernel::zz_new_test $(awk -v l="$lim" 'BEGIN { printf "%.3f", l * 0.15 }')" >> "$d/pass-$p.txt"
      awk -v l="$lim" '{ printf "%d\n", $1 + l * 0.15 + 0.5 }' "$d/pass-$p.time" > "$d/x" && mv "$d/x" "$d/pass-$p.time"
    done
    fails "shard: $a shard $n with a new target of 15% of its budget a pass" "$(verdict $C shard "$d" $n)"
  done
done

# ── Weights drift ──────────────────────────────────────────────────────────
# Run 47949394124 (2026-12-07, commit 336dcb18): attempt 1 failed on
# mail_queue_test, 20.2 s against its weight of 9.7 at its runner index, one
# slow pass of two; attempt 2 passed.
C=drift-47949394124
v1=$(verdict $C drift "$FIX/$C"/a1/shard-{1,2,3,4})
v2=$(verdict $C drift "$FIX/$C"/a2/shard-{1,2,3,4})
same "drift: run 47949394124" "$v1" "$v2"
for a in a1 a2; do
  for t in trovato-kernel::mail_queue_test trovato-kernel::field_index_test; do
    copy $C $a "$WORK/s"
    for n in 1 2 3 4; do times "$WORK/s/shard-$n/pass-1.txt" $t 2.2; times "$WORK/s/shard-$n/pass-2.txt" $t 2.2; done
    fails "drift: $a with ${t#*::} slower by more than twice in both passes" "$(verdict $C drift "$WORK"/s/shard-{1,2,3,4})"
  done
done

# ── Target time budget and Slow test budget ────────────────────────────────
# Run 47930242979 (2026-12-07, B488's branch): on attempt 1 four of
# zz_operator_cli_test's tests took 61 to 75 s in one pass, a wait the test
# runs into, not the code under it, which failed both gates; attempt 2
# passed both.
C=target-slow-47930242979
for g in target slow; do
  v1=$(verdict $C $g "$FIX/$C"/a1/shard-1/pass-{1,2}.tests)
  v2=$(verdict $C $g "$FIX/$C"/a2/shard-1/pass-{1,2}.tests)
  same "$g: run 47930242979" "$v1" "$v2"
done
for a in a1 a2; do
  # The largest target with no @target line, doubled in both passes.
  big=$(awk '{ s[$1] += $NF } END { for (k in s) print s[k], k }' "$FIX/$C/$a/shard-1/pass-2.tests" \
    | sort -rn | awk -v allow="$FIX/$C/slow-tests.txt" '
        BEGIN { while ((getline l < allow) > 0) if (l ~ /^@target/) { split(l, f, /[ |]+/); al[f[2]] = 1 } }
        !($2 in al) && !done { print $2; done = 1 }')
  copy $C $a "$WORK/s"
  for p in 1 2; do
    awk -v t="$big" '$1 == t { $NF = sprintf("%.3f", $NF * 2) } { print }' "$WORK/s/shard-1/pass-$p.tests" > "$WORK/x" && mv "$WORK/x" "$WORK/s/shard-1/pass-$p.tests"
    awk -v t="$big" '$1 == t { $NF = sprintf("%.3f", $NF * 2) } { print }' "$WORK/s/shard-1/pass-$p.txt" > "$WORK/x" && mv "$WORK/x" "$WORK/s/shard-1/pass-$p.txt"
  done
  fails "target: $a with ${big#*::} doubled" "$(verdict $C target "$WORK"/s/shard-1/pass-{1,2}.tests)"
  copy $C $a "$WORK/s"
  for p in 1 2; do echo "trovato-kernel::front_page_test a_slow_new_test 33.000" >> "$WORK/s/shard-1/pass-$p.tests"; done
  fails "slow: $a with a new test of 33 s in both passes" "$(verdict $C slow "$WORK"/s/shard-1/pass-{1,2}.tests)"
  # The slowest test not on the allowlist, by its faster pass, grown to 36 s
  # in both passes (at least doubled): an existing test that got slower.
  awk 'NF >= 3 { n = $1; for (i = 2; i < NF; i++) n = n " " $i; if (!(n in lo) || $NF < lo[n]) lo[n] = $NF }
       END { for (k in lo) print lo[k] "\t" k }' "$FIX/$C/$a/shard-1/pass-1.tests" "$FIX/$C/$a/shard-1/pass-2.tests" | sort -rn > "$WORK/lo"
  pick=$(awk -F '\t' -v allow="$FIX/$C/slow-tests.txt" '
        BEGIN { while ((getline l < allow) > 0) { split(l, f, "|"); gsub(/^[ \t]+|[ \t]+$/, "", f[1]); sub(/^@target[ \t]+/, "", f[1]); al[f[1]] = 1 } }
        { split($2, w, " "); if (!done && !($2 in al) && !(w[1] in al)) { print; done = 1 } }' "$WORK/lo")
  t=$(printf '%s' "$pick" | cut -f 2)
  fac=$(printf '%s' "$pick" | awk -F '\t' '{ f = 36 / $1; if (f < 2) f = 2; printf "%.3f", f }')
  copy $C $a "$WORK/s"
  for p in 1 2; do
    awk -v t="$t" -v f="$fac" '{ n = $1; for (i = 2; i < NF; i++) n = n " " $i } n == t { $NF = sprintf("%.3f", $NF * f) } { print }' "$WORK/s/shard-1/pass-$p.tests" > "$WORK/x" && mv "$WORK/x" "$WORK/s/shard-1/pass-$p.tests"
  done
  fails "slow: $a with its slowest test off the allowlist grown to 36 s ($(echo "$t" | cut -c1-60)...)" "$(verdict $C slow "$WORK"/s/shard-1/pass-{1,2}.tests)"
done

# ── What the faster pass would hide, and what the calibration would ───────
C=target-slow-47930242979
for a in a1 a2; do
  # A test that slows on a database used once: 4 s, then 95 s.
  copy $C $a "$WORK/s"
  echo "trovato-kernel::cache_test slows_on_a_used_database 4.000" >> "$WORK/s/shard-1/pass-1.tests"
  echo "trovato-kernel::cache_test slows_on_a_used_database 95.000" >> "$WORK/s/shard-1/pass-2.tests"
  fails "slow: $a with a test of 4 s in pass 1 and 95 s in pass 2" "$(verdict $C slow "$WORK"/s/shard-1/pass-{1,2}.tests)"
  # Five new tests of 2 s in pass 1 and 31 s in pass 2 in one target.
  copy $C $a "$WORK/s"
  for i in 1 2 3 4 5; do
    echo "trovato-kernel::cache_test new_$i 2.000" >> "$WORK/s/shard-1/pass-1.tests"
    echo "trovato-kernel::cache_test new_$i 31.000" >> "$WORK/s/shard-1/pass-2.tests"
  done
  fails "target: $a with five new tests costing 155 s in pass 2 alone" "$(verdict $C target "$WORK"/s/shard-1/pass-{1,2}.tests)"
done
# Every test slower by 1.6, which raises the runner index with it: the
# normalized budget reads it as a slow runner, the wall ceiling does not.
C=suite-48426778703
copy $C a1 "$WORK/s"
d="$WORK/s/shard-1"
for p in 1 2; do
  awk '{ $NF = sprintf("%.3f", $NF * 1.6) } { print }' "$d/pass-$p.txt" > "$d/x" && mv "$d/x" "$d/pass-$p.txt"
  awk '{ printf "%d\n", $1 * 1.6 }' "$d/pass-$p.time" > "$d/x" && mv "$d/x" "$d/pass-$p.time"
done
fails "shard: a1 shard 1 with every target and pass 1.6 times slower" "$(verdict $C shard "$d" 1)"
# A scale the fit would never write takes targets out of the index.
mkdir -p "$WORK/c"
cp "$FIX/$C/budgets.txt" "$FIX/$C/slow-tests.txt" "$WORK/c/"
awk '/^[a-z_-]+::/ && NF == 2 { print $0, "1.0"; next } { print }' "$FIX/$C/weights.txt" > "$WORK/c/weights.txt"
if ! BUDGETS="$WORK/c/budgets.txt" WEIGHTS="$WORK/c/weights.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$FIX/$C"/a1/shard-{1,2,3,4} > "$WORK/out" 2>&1 \
  && grep -q "must be a number from 0 to under 0.8" "$WORK/out"; then
  pass "weights: a scale of 1.0 is refused"
else
  fail "weights: a scale of 1.0 is refused"
fi

echo
if [ "$FAILS" -gt 0 ]; then
  echo "$FAILS check(s) failed"
  exit 1
fi
echo "every check passed"
