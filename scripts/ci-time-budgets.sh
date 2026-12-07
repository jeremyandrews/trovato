#!/usr/bin/env bash
#
# The Test shards' time budgets, beyond the one for a single test
# (scripts/ci-slow-tests.sh). Each gate reads timings a shard recorded, never
# a job's wall clock, so a given set of artifacts always gets the same answer.
# The numbers are in .config/ci-budgets.txt; docs/testing-ci.md ("Keeping
# tests short") says what each gate is for and how to fix a red one.
#
#   ./scripts/ci-time-budgets.sh target <pass-1.tests> <pass-2.tests>
#       Each integration target's tests, their own times over both passes
#       added together, held to the `target` budget, or to twice its
#       `@target` line in .config/slow-tests.txt.
#   ./scripts/ci-time-budgets.sh shard <dir> <shard number>
#       One shard's own work: both integration passes, the first of which
#       builds and links its test binaries, held to its `shard<N>` budget,
#       or `shard` when it has none, with
#       the shard's ten most expensive targets. Reported, not failed, when
#       the shard restored no exact cache.
#   ./scripts/ci-time-budgets.sh drift <dir>...
#       Every shard's targets, divided by the shard's runner index (below),
#       against their weights in .config/ci-test-weights.txt, by the `drift`
#       factor.
#   ./scripts/ci-time-budgets.sh suite <dir>...
#       Every shard's test time, both passes, divided by that shard's runner
#       index (below) and added up, against the last `suite` baseline plus
#       `suite_tolerance` percent.
#   ./scripts/ci-time-budgets.sh summary <dir>...
#       A Markdown table of the shards and the suite against their budgets,
#       for the job summary. Never fails on a budget.
#
# A <dir> is one shard's `test-timings-shard-N` artifact (or its
# target/ci-timings): `pass-N.txt` from scripts/ci-test-shard.sh's
# TIMINGS_FILE, `pass-N.time` from its PASS_TIME_FILE, and `cache-hit.txt`,
# rust-cache's `cache-hit` output, written by the Test job. A report that is
# missing or empty fails every gate that reads it: a budget checked against
# nothing would pass for ever.
#
# REPORT_ONLY=1 turns the drift and suite failures into warnings: `main`
# runs them that way, after the pull request that changed the numbers has
# already passed them, so a slow runner on `main` reddens nothing.
#
# Free of bash-4isms, like scripts/ci-test-shard.sh, so it runs on macOS.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BUDGETS="${BUDGETS:-$ROOT/.config/ci-budgets.txt}"
ALLOW="${ALLOW:-$ROOT/.config/slow-tests.txt}"
WEIGHTS="${WEIGHTS:-$ROOT/.config/ci-test-weights.txt}"
REPORT_ONLY="${REPORT_ONLY:-}"

# To stderr, so a gate called inside $(...) still shows why it stopped.
die() { echo "::error::$*" >&2; exit 1; }

# budget <name>: the last `<name> <value>` line of the budgets file.
budget() {
  local v
  [ -r "$BUDGETS" ] || die "cannot read the budgets file $BUDGETS"
  v=$(awk -v k="$1" '{ sub(/#.*/, "") } $1 == k { v = $2 } END { print v }' "$BUDGETS")
  printf '%s\n' "$v" | grep -Eq '^[0-9]+(\.[0-9]+)?$' \
    || die "no \`$1 <seconds>\` line in .config/ci-budgets.txt, or its value is not a number: '$v'"
  echo "$v"
}

# shard_budget <N>: shard N's own `shard<N>` line, else `shard`.
shard_budget() {
  if [ -r "$BUDGETS" ] && awk -v k="shard$1" '{ sub(/#.*/, "") } $1 == k { f = 1 } END { exit !f }' "$BUDGETS"; then
    budget "shard$1"
  else
    budget shard
  fi
}

# need <file>...: fail on a report that is missing or empty.
need() {
  local f
  for f in "$@"; do
    [ -s "$f" ] || die "report $f is missing or empty; the budget cannot be checked against nothing"
  done
}

# dir <path>: a downloaded artifact keeps target/'s layout when it holds the
# JUnit report too (shards 1 and 2), so its timings are one level down.
dir() { if [ -d "$1/ci-timings" ]; then echo "$1/ci-timings"; else echo "$1"; fi; }

# seconds <file>: the one number in a pass-N.time file.
seconds() {
  need "$1"
  awk 'NR == 1 && $1 ~ /^[0-9]+(\.[0-9]+)?$/ { print $1; ok = 1 } END { exit !ok }' "$1" \
    || die "report $1 does not hold a number of seconds"
}

# per_target <report>...: `<seconds> <target>`, every line of a target added,
# slowest first, unrounded so a comparison sees what was measured. A line's
# seconds are its last field: a `pass-N.txt` line is `<target> <seconds>`, a
# `pass-N.tests` line `<target> <test name> <seconds>`. A report with a line
# that is not that shape, or with no timing at all, fails: one that holds
# nothing usable would otherwise pass every budget.
per_target() {
  local f
  need "$@"
  for f in "$@"; do
    awk 'NF == 0 { next }
         NF < 2 || $NF !~ /^[0-9]+(\.[0-9]+)?$/ { printf "::error::report %s line %d is not `<target> [<test>] <seconds>`: %s\n", FILENAME, FNR, $0 > "/dev/stderr"; bad = 1; exit }
         { n++ }
         END { if (bad) exit 1; if (n == 0) { printf "::error::report %s holds no timings\n", FILENAME > "/dev/stderr"; exit 1 } }' "$f" || exit 1
  done
  awk 'NF >= 2 { s[$1] += $NF } END { for (k in s) printf "%.3f %s\n", s[k], k }' "$@" | sort -k1,1 -rn -k2,2
}

# cache_hit <dir>: true when the shard restored rust-cache's exact key, false
# when it did not. Anything else fails: an unreadable value must not pass as
# a cold cache, which excuses a shard from its budget.
cache_hit() {
  local v
  need "$1/cache-hit.txt"
  v=$(awk 'NR == 1 { print $1 }' "$1/cache-hit.txt")
  case "$v" in
    true) return 0 ;;
    false) return 1 ;;
    *) die "report $1/cache-hit.txt holds '$v', not true or false" ;;
  esac
}

# work <dir>: the shard's two passes, in whole seconds.
work() {
  local a b
  # `|| exit`: called inside $(...), where bash does not apply `set -e`.
  a=$(seconds "$1/pass-1.time") || exit 1
  b=$(seconds "$1/pass-2.time") || exit 1
  awk -v a="$a" -v b="$b" 'BEGIN { printf "%d\n", a + b + 0.5 }'
}

baseline() {
  [ -r "$BUDGETS" ] || die "cannot read the budgets file $BUDGETS"
  awk '/^[ \t]*suite[ \t]/ {
         split($0, f, "|"); r = f[2]; gsub(/^[ \t]+|[ \t]+$/, "", r)
         n = split(f[1], v, " ")
         if (n != 2 || v[2] !~ /^[0-9]+$/ || r == "") { bad = $0; next }
         b = v[2]
       }
       END {
         if (bad != "") { print "::error::malformed suite line in .config/ci-budgets.txt (want `suite <seconds> | <reason>`): " bad > "/dev/stderr"; exit 1 }
         if (b == "") { print "::error::no `suite <seconds> | <reason>` line in .config/ci-budgets.txt" > "/dev/stderr"; exit 1 }
         print b
       }' "$BUDGETS"
}

gate_fail() { # gate_fail <message>: an error, or with REPORT_ONLY a warning
  if [ -n "$REPORT_ONLY" ]; then echo "::warning::$*"; else echo "::error::$*"; FAILED=1; fi
}

# runner <dir>: `<test seconds> <index> <normalized seconds> <targets indexed>`
# for one shard. Its test time is every target's time over both passes. Its
# runner index is how fast this runner ran the targets it shares with
# .config/ci-test-weights.txt: the median, over the shard's targets weighted
# there at `index_min` seconds or more, of measured time over weight. On a
# runner a tenth slower every one of those targets takes about a tenth
# longer and the index is about 1.1; a pull request that slows one target,
# or adds one, moves the median of fifty or more by nothing. The normalized
# seconds are the test time divided by the index: what the shard's tests
# would have taken on the runner the weights were measured on. With fewer
# than five such targets the index is 1, unmeasured.
runner() {
  local d=$1 min
  min=$(budget index_min) || exit 1
  [ -r "$WEIGHTS" ] || die "cannot read the target weights file $WEIGHTS"
  per_target "$d/pass-1.txt" "$d/pass-2.txt" > "$TMP/runner"
  awk -v wf="$WEIGHTS" -v min="$min" '
    BEGIN {
      while ((getline line < wf) > 0) {
        sub(/#.*/, "", line)
        if (line !~ /[^ \t]/) continue
        split(line, c, " ")
        if (c[1] !~ /^@/) w[c[1]] = c[2] + 0
      }
    }
    { total += $1; if (($2 in w) && w[$2] >= min) printf "%.6f\n", $1 / w[$2] > "/dev/stderr" }
    END { printf "%.3f\n", total }' "$TMP/runner" 2> "$TMP/ratios" > "$TMP/total"
  sort -n "$TMP/ratios" | awk -v t="$(cat "$TMP/total")" '
    { r[NR] = $1 }
    END {
      if (NR < 5) idx = 1
      else if (NR % 2) idx = r[(NR + 1) / 2]
      else idx = (r[NR / 2] + r[NR / 2 + 1]) / 2
      printf "%.1f %.3f %.1f %d\n", t, idx, t / idx, NR
    }'
}

cmd_target() {
  [ "$#" -gt 0 ] || die "usage: $0 target <pass-N.tests>..."
  local limit out
  limit=$(budget target)
  per_target "$@" > "$TMP/targets"
  echo "targets with the most test time, both passes:"
  awk 'NR <= 10 { printf "  %8.1f s  %s\n", $1, $2 }' "$TMP/targets"
  # Allowlist lines for a target: `@target <package>::<target> | <seconds> | <reason>`.
  out=$(awk -v limit="$limit" -v allow="$ALLOW" '
    BEGIN {
      while ((getline line < allow) > 0) {
        if (line !~ /^[ \t]*@target[ \t]/) continue
        n = split(line, f, "|")
        name = f[1]; sub(/^[ \t]*@target[ \t]+/, "", name); gsub(/[ \t]+$/, "", name)
        reason = f[3]; gsub(/^[ \t]+|[ \t]+$/, "", reason)
        if (n < 3 || name == "" || f[2] + 0 <= 0 || reason == "") { printf "malformed @target line in .config/slow-tests.txt (want @target name | seconds | reason): %s\n", line; continue }
        rec[name] = f[2] + 0
      }
    }
    {
      if ($2 in rec) {
        if ($1 > 2 * rec[$2])
          printf "%s took %.1f s of test time over both passes, over twice the %.1f s its @target line in .config/slow-tests.txt records. Make it faster, or write its new time and reason there: @target %s | %.1f | <reason>\n", $2, $1, rec[$2], $2, $1
      } else if ($1 > limit) {
        printf "%s took %.1f s of test time over both passes, over the %s s target budget (.config/ci-budgets.txt). Make it faster, or add to .config/slow-tests.txt: @target %s | %.1f | <why it cannot be faster>\n", $2, $1, limit, $2, $1
      }
    }' "$TMP/targets")
  if [ -n "$out" ]; then
    printf '%s\n' "$out" | sed 's/^/::error::/'
    exit 1
  fi
  echo "every target is inside the ${limit} s target budget or its @target line."
}

cmd_shard() {
  [ "$#" -eq 2 ] || die "usage: $0 shard <dir> <shard number>"
  local d limit p1 p2 total tests1 build
  d=$(dir "$1")
  limit=$(shard_budget "$2")
  p1=$(seconds "$d/pass-1.time"); p2=$(seconds "$d/pass-2.time")
  total=$(awk -v a="$p1" -v b="$p2" 'BEGIN { printf "%d\n", a + b + 0.5 }')
  per_target "$d/pass-1.txt" "$d/pass-2.txt" > "$TMP/targets"
  tests1=$(awk '{ s += $NF } END { printf "%.0f", s }' "$d/pass-1.txt")
  build=$(awk -v a="$p1" -v b="$tests1" 'BEGIN { printf "%.0f", a - b }')
  echo "this shard's own work: ${total} s against shard $2's ${limit} s budget (.config/ci-budgets.txt)"
  # The rest of the pass is mostly building and linking, plus the script's
  # few seconds of `cargo metadata` and partitioning.
  echo "  pass 1: ${p1} s, of which ${tests1} s running targets and ${build} s building, linking and setting up"
  echo "  pass 2: ${p2} s"
  echo "its ten most expensive targets, both passes:"
  awk 'NR <= 10 { printf "  %8.1f s  %s\n", $1, $2 }' "$TMP/targets"
  if [ "$total" -le "${limit%.*}" ]; then
    echo "inside the shard budget."
    return
  fi
  local msg="this shard spent ${total} s in its integration passes, over shard $2's ${limit} s budget in .config/ci-budgets.txt (the table above says where). Make the targets at the top faster; or, if the other shards have room, refresh their weights in .config/ci-test-weights.txt (docs/testing-ci.md, Remeasuring) so the partition moves targets off this one; or raise the budget with a reason by writing \`shard$2 <seconds>\` in .config/ci-budgets.txt, with the job's timeout-minutes"
  if ! cache_hit "$d"; then
    echo "::warning::$msg. Not failed: this shard restored no exact cache, so its build is not comparable."
    return
  fi
  echo "::error::$msg."
  exit 1
}

cmd_drift() {
  [ "$#" -gt 0 ] || die "usage: $0 drift <dir>..."
  local factor d out idx
  factor=$(budget drift)
  [ -r "$WEIGHTS" ] || die "cannot read the target weights file $WEIGHTS"
  # Each shard's targets divided by its runner index (see runner), so a
  # target is compared with its weight on the weights' own scale, not
  # stretched by the runner it drew.
  : > "$TMP/drift"
  for d in "$@"; do
    d=$(dir "$d")
    idx=$(runner "$d" | awk '{ print $2 }') || exit 1
    per_target "$d/pass-1.txt" "$d/pass-2.txt" | awk -v i="$idx" '{ printf "%.3f %s\n", $1 / i, $2 }' >> "$TMP/drift"
  done
  awk '{ s[$2] += $1 } END { for (k in s) printf "%.3f %s\n", s[k], k }' "$TMP/drift" | sort -k1,1 -rn -k2,2 > "$TMP/targets"
  out=$(awk -v f="$factor" -v wf="$WEIGHTS" '
    BEGIN {
      dflt = 10
      while ((getline line < wf) > 0) {
        sub(/#.*/, "", line)
        if (line !~ /[^ \t]/) continue
        split(line, c, " ")
        if (c[1] == "@default") dflt = c[2] + 0
        else if (c[1] !~ /^@/) w[c[1]] = c[2] + 0
      }
    }
    {
      m = $1; k = $2
      if (!(k in w)) {
        if (m > 2 * dflt)
          printf "%s measured %.1f s over both passes at its runner index and is not in .config/ci-test-weights.txt, so it is scheduled at @default (%s), over twice that. Add the line: %s %.1f\n", k, m, dflt, k, m
        next
      }
      x = w[k]
      # Within @default seconds of its weight, a target is close enough: the
      # partition cannot place a few seconds better.
      if (m - x <= dflt && x - m <= dflt) next
      if (m > f * x || x > f * m)
        printf "%s measured %.1f s over both passes at its runner index, against its weight of %s in .config/ci-test-weights.txt, more than %s times off. Change its line to: %s %.1f\n", k, m, x, f, k, m
    }' "$TMP/targets")
  if [ -n "$out" ]; then
    FAILED=0
    while IFS= read -r line; do gate_fail "$line"; done <<EOF
$out
EOF
    echo "The partition schedules targets by these weights: update them in the same pull request (docs/testing-ci.md, Remeasuring)."
    [ "$FAILED" -eq 0 ] || exit 1
    return
  fi
  echo "every target is within ${factor} times its weight in .config/ci-test-weights.txt."
}

cmd_suite() {
  [ "$#" -gt 0 ] || die "usage: $0 suite <dir>..."
  local base tol d r total=0 wall=0 n=0 ceiling pct
  base=$(baseline); tol=$(budget suite_tolerance)
  echo "each shard's test time over both passes, and its runner index against .config/ci-test-weights.txt:"
  for d in "$@"; do
    n=$((n + 1))
    d=$(dir "$d")
    r=$(runner "$d") || exit 1
    wall=$((wall + $(work "$d")))
    total=$(awk -v a="$total" -v b="$(echo "$r" | awk '{ print $3 }')" 'BEGIN { printf "%.1f", a + b }')
    echo "$r" | awk -v n="$n" '{ printf "  shard %d: %.0f s of tests, runner index %.3f (from %d targets), %.0f s normalized\n", n, $1, $2, $4, $3 }'
  done
  total=$(awk -v t="$total" 'BEGIN { printf "%d", t + 0.5 }')
  ceiling=$(awk -v b="$base" -v t="$tol" 'BEGIN { printf "%d", b * (1 + t / 100) }')
  pct=$(awk -v a="$total" -v b="$base" 'BEGIN { printf "%+.1f", (a - b) * 100 / b }')
  echo "the suite: ${total} s of normalized test time over $# shard(s), ${pct}% against the ${base} s baseline (fails over ${ceiling} s, ${tol}% over); its integration passes took ${wall} s of wall time"
  if [ "$total" -gt "$ceiling" ]; then
    FAILED=0
    gate_fail "the suite's tests took ${total} s of normalized test time, ${pct}% over the ${base} s baseline in .config/ci-budgets.txt. Make the new or slower tests faster, or, if the time is worth it, add a line under the last \`suite\` line there: suite ${total} | <date and run>: <why the added time is worth it>"
    [ "$FAILED" -eq 0 ] || exit 1
    return
  fi
  if [ "$total" -lt "$base" ]; then
    echo "under the baseline: a pull request that made the tests faster may lower it with a new line, suite ${total} | <date and run>: <what got faster>"
  fi
}

cmd_summary() {
  [ "$#" -gt 0 ] || die "usage: $0 summary <dir>... (shard 1 first)"
  local limit base tol wall=0 norm=0 d w n=0 hit r
  base=$(baseline); tol=$(budget suite_tolerance)
  echo "### Test shard time budgets"
  echo
  echo "Each shard's two integration passes (building, linking and running its targets) against its budget, and its tests' time divided by its runner index (\`.config/ci-budgets.txt\`, docs/testing-ci.md)."
  echo
  echo "| Shard | Own work | Budget | Used | Exact cache | Test time | Runner index | Normalized |"
  echo "| --- | --- | --- | --- | --- | --- | --- | --- |"
  for d in "$@"; do
    n=$((n + 1))
    limit=$(shard_budget "$n")
    d=$(dir "$d")
    w=$(work "$d")
    r=$(runner "$d") || exit 1
    wall=$((wall + w))
    norm=$(awk -v a="$norm" -v b="$(echo "$r" | awk '{ print $3 }')" 'BEGIN { printf "%.1f", a + b }')
    if cache_hit "$d"; then hit=yes; else hit=no; fi
    echo "$r" | awk -v n="$n" -v w="$w" -v l="$limit" -v h="$hit" '{ printf "| %d | %d s | %d s | %.0f%% | %s | %.0f s | %.3f | %.0f s |\n", n, w, l, w * 100 / l, h, $1, $2, $3 }'
  done
  awk -v t="$wall" -v nm="$norm" -v b="$base" -v tol="$tol" 'BEGIN {
    printf "| All | %d s | | | | | | %.0f s: %+.1f%% against the %d s baseline, fails over %d s |\n", t, nm, (nm - b) * 100 / b, b, b * (1 + tol / 100) }'
}

[ "$#" -ge 1 ] || { sed -n '3,30p' "$0" >&2; exit 2; }
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
FAILED=0
sub=$1; shift
case "$sub" in
  target) cmd_target "$@" ;;
  shard) cmd_shard "$@" ;;
  drift) cmd_drift "$@" ;;
  suite) cmd_suite "$@" ;;
  summary) cmd_summary "$@" ;;
  *) echo "unknown gate: $sub (target, shard, drift, suite or summary)" >&2; exit 2 ;;
esac
