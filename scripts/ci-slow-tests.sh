#!/usr/bin/env bash
#
# The per-test time budget: warn when a test runs longer than LIMIT seconds
# (30) and is not on the allowlist in .config/slow-tests.txt, and fail when it
# is over the blocking line: twice the limit (`test_block` in
# .config/ci-budgets.txt), or a tenth over it (`own_tolerance`) for a test
# whose file this change touches (scripts/ci-time-limits.sh).
#
#   ./scripts/ci-slow-tests.sh target/nextest/ci/junit.xml target/ci-timings/*.tests
#
# Three kinds of report, told apart by extension:
#
#   *.xml    a nextest JUnit report (the `ci` profile in .config/nextest.toml
#            writes one): the unit tests. One entry per test:
#            `<binary id> <test name>`.
#   *.tests  a per-test file from scripts/ci-test-shard.sh: the integration
#            tests, `<package>::<target> <test name> <seconds>`, as libtest's
#            `--report-time` measured them.
#   other    one `<name> <seconds>` line per entry; the doc tests, one entry
#            per crate (`doc::<crate>`), since rustdoc cannot time a single
#            doc test on a stable toolchain.
#
# The allowlist names a test, or a whole integration target. A target entry
# covers each of its tests, and is for one case only: a target whose tests
# queue on one lock by design. libtest times a test from its start, so a test
# that waited for the lock is charged the wait, and the last one in the queue
# carries nearly the whole target's time.
#
# An allowlisted entry is not exempt for ever: its limit is twice the time it
# was recorded at, so a slow test that gets slower is still caught.
#
# Why this exists: CI wall clock is set by the slowest shard, and a shard is a
# sum of these. Nothing stopped one test from adding a minute to every pull
# request; the 30 s line makes adding one a decision written down with a
# reason, in a file a reviewer reads.
set -euo pipefail

LIMIT="${LIMIT:-30}"
ROOT=$(cd "$(dirname "$0")/.." && pwd)
ALLOW="${ALLOW:-$ROOT/.config/slow-tests.txt}"
LIMITS_REPORT=""
if [ "${OVER_BUDGET:-}" = report ]; then LIMITS_REPORT=list; fi
# shellcheck source=scripts/ci-time-limits.sh
. "$ROOT/scripts/ci-time-limits.sh"

if [ "$#" -eq 0 ]; then
  echo "usage: $0 <junit.xml | timings.txt>..." >&2
  exit 2
fi

ENTRIES=$(mktemp)
PASSES=$(mktemp)
CALIB=$(mktemp)
WORK_HI=$(mktemp)
ONE=$(mktemp -d)
trap 'rm -rf "$ENTRIES" "$PASSES" "$CALIB" "$WORK_HI" "$ONE"' EXIT
TESTS_REPORTS=""
# shellcheck disable=SC2034 # ci-time-limits.sh reads it
LIMITS_TMP=$ONE
# How far over its limit a test blocks, as a factor, and how far one this
# change touched may be over it, in percent.
BLOCK=$("$ROOT/scripts/ci-time-budgets.sh" number test_block) || exit 1
OWN=$("$ROOT/scripts/ci-time-budgets.sh" number own_tolerance) || exit 1

# A shard that ran its tests once (a `passes.txt` of 1 beside its reports) is
# read as the two passes scripts/ci-time-budgets.sh makes of it: the single one
# twice, but for the targets that ran again. Without that file, a report that is
# missing fails, below.
for report in "$@"; do
  case "$report" in */pass-[0-9]*.tests) ;; *) continue ;; esac
  d=$(dirname "$report")
  if [ -e "$d/passes.txt" ] && [ "$(cat "$d/passes.txt")" = 1 ]; then
    if [ "$#" -ne 2 ] || [ "$1" != "$d/pass-1.tests" ] || [ "$2" != "$d/pass-2.tests" ]; then
      echo "::error::a shard of one pass is checked by its pass-1.tests and pass-2.tests alone"
      exit 1
    fi
    "$ROOT/scripts/ci-time-budgets.sh" two-passes "$d" "$ONE" || exit 1
    set -- "$ONE/pass-1.tests" "$ONE/pass-2.tests"
    break
  fi
done

for report in "$@"; do
  if [ ! -s "$report" ]; then
    echo "::error::report $report is missing or empty; the budget cannot be checked against nothing"
    exit 1
  fi
  case "$report" in
    *.xml)
      # JUnit attributes are XML-escaped, so parse it as XML rather than with
      # a regular expression. One `<name>\t<seconds>` line per test case.
      python3 - "$report" >> "$ENTRIES" <<'PY'
import sys
import xml.etree.ElementTree as ET

for case in ET.parse(sys.argv[1]).getroot().iter("testcase"):
    print(f"{case.get('classname')} {case.get('name')}\t{float(case.get('time', 0)):.3f}")
PY
      ;;
    *.tests)
      # Gathered, and read after the loop: a test's two passes are one entry.
      awk 'NF >= 3 { t = $2; for (i = 3; i < NF; i++) t = t " " $i; print $1 " " t "\t" $NF }' "$report" >> "$PASSES"
      TESTS_REPORTS="$TESTS_REPORTS $report"
      ;;
    *)
      awk 'NF >= 2 { print $1 "\t" $2 }' "$report" >> "$ENTRIES"
      ;;
  esac
done

# An integration test runs in both passes of a shard, on one runner minutes
# apart. Its entry is the faster of the two: a pass that a neighbour, a lock
# wait or a one off timeout slowed is the slower one, and a test slow in
# every pass is slow in this too. It is divided by its target's calibration
# (scripts/ci-time-budgets.sh, `measure`): the seconds it would have taken
# on the runner the weights were measured on, so a test near the line is
# judged the same on either kind of GitHub runner. The calibration needs the
# shard's `pass-1.txt` and `pass-2.txt` beside the reports, as CI has them;
# without them it is 1. Unit and doc tests are timed once, as they were.
if [ -n "$TESTS_REPORTS" ]; then
  dir1=""
  for r in $TESTS_REPORTS; do
    case "$r" in */pass-[0-9]*.tests) ;; *) dir1="-"; break ;; esac
    if [ -z "$dir1" ]; then dir1=$(dirname "$r"); elif [ "$dir1" != "$(dirname "$r")" ]; then dir1="-"; break; fi
  done
  if [ "$dir1" != "-" ] && [ -s "$dir1/pass-1.txt" ] && [ -s "$dir1/pass-2.txt" ]; then
    "$ROOT/scripts/ci-time-budgets.sh" calibration "$dir1" > "$CALIB" || exit 1
    echo "integration tests: the faster pass, divided by the target's calibration (scripts/ci-time-budgets.sh)"
  else
    echo "integration tests: the faster pass (no calibration: the reports are not one shard's timings)"
  fi
  awk -F '\t' -v cf="$CALIB" -v hi="$WORK_HI" '
    BEGIN { while ((getline line < cf) > 0) { split(line, c, " "); cal[c[1]] = c[2] + 0 } }
    { if (!($1 in lo) || $2 < lo[$1]) lo[$1] = $2; if (!($1 in up) || $2 > up[$1]) up[$1] = $2 }
    END {
      for (k in lo) {
        t = k; sub(/ .*$/, "", t)
        cf1 = ((t in cal) && cal[t] > 0) ? cal[t] : 1
        printf "%s\t%.3f\n", k, lo[k] / cf1
        printf "%s\t%.3f\n", k, up[k] / cf1 > hi
      }
    }' "$PASSES" >> "$ENTRIES"
fi

echo "slowest entries:"
# awk takes the first ten rather than `head`, which exits early and, under
# pipefail, fails the script on sort's SIGPIPE.
sort -t "$(printf '\t')" -k2,2 -rn "$ENTRIES" | awk -F '\t' 'NR <= 10 { printf "  %8.1f s  %s\n", $2, $1 }'

# Allowlist lines: `<name> | <recorded seconds> | <reason>`; `#` starts a
# comment. One line an entry over its limit, for `judge`, and a malformed line
# as an error of its own.
advice="Make it faster, or add it to .config/slow-tests.txt with its measured time and the reason it cannot be."
awk -F '\t' -v OFS='\t' -v limit="$LIMIT" -v allow="$ALLOW" -v block="$BLOCK" -v advice="$advice" -v bad="$ONE/malformed" -v every="$ONE/values" '
  BEGIN {
    while ((getline line < allow) > 0) {
      if (line ~ /^[ \t]*(#|$)/) continue
      # `@target` lines belong to the per target budget, scripts/ci-time-budgets.sh.
      if (line ~ /^[ \t]*@target[ \t]/) continue
      n = split(line, f, "|")
      if (n < 3) { printf "malformed line in .config/slow-tests.txt (want name | seconds | reason): %s\n", line > bad; continue }
      name = f[1]; gsub(/^[ \t]+|[ \t]+$/, "", name)
      rec[name] = f[2] + 0
    }
  }
  {
    # A target entry covers the tests of that target: `<target> <test>`.
    key = $1
    if (!(key in rec)) { sp = index(key, " "); if (sp > 0 && (substr(key, 1, sp - 1) in rec)) key = substr(key, 1, sp - 1) }
    l = (key in rec) ? 2 * rec[key] : limit
    print "test", $1, $2, l > every
    if (key in rec) {
      if ($2 > 2 * rec[key])
        print $1, $2, 2 * rec[key], 2 * rec[key] * block, sprintf("took %.1f s, over twice the %.1f s %s is allowlisted at", $2, rec[key], key), advice
    } else if ($2 > limit) {
      print $1, $2, limit, limit * block, sprintf("took %.1f s, over the %d s budget, and is not in .config/slow-tests.txt", $2, limit), advice
    }
  }' "$ENTRIES" > "$ONE/over"

# The backstop for the slower pass: a test that is fast in one pass and over
# three times the budget in the other (a test that slows on a database used
# once, say) still fails, whoever changed it. One off stalls seen in CI
# (zz_operator_cli_test, 61 to 75 s in one pass) stay under it. Allowlisted
# tests have their own line, twice their recorded time, on the faster pass.
awk -F '\t' -v limit="$LIMIT" -v allow="$ALLOW" '
  BEGIN {
    while ((getline line < allow) > 0) {
      if (line ~ /^[ \t]*(#|$)/ || line ~ /^[ \t]*@target[ \t]/) continue
      split(line, f, "|"); name = f[1]; gsub(/^[ \t]+|[ \t]+$/, "", name); rec[name] = 1
    }
  }
  {
    key = $1; sp = index(key, " ")
    if ((key in rec) || (sp > 0 && (substr(key, 1, sp - 1) in rec))) next
    if ($2 > 3 * limit) printf "::error::%s took %.1f s in its slower pass, over three times the %d s budget, and is not in .config/slow-tests.txt\n", $1, $2, limit
  }' "$WORK_HI" > "$ONE/slower"

failed=0
if [ -s "$ONE/malformed" ]; then sed 's/^/::error::/' "$ONE/malformed"; failed=1; fi
# Every value beside its limit, for scripts/ci-time-budgets.sh `values`.
if [ "${OVER_BUDGET:-}" = values ]; then
  if [ "$failed" -eq 0 ]; then cat "$ONE/values"; fi
  exit "$failed"
fi
judge "$ONE/over" "$OWN" || failed=1
if [ -s "$ONE/slower" ]; then cat "$ONE/slower"; failed=1; fi
# scripts/ci-time-budgets.sh `over` asks for the list, not the verdict.
[ "$LIMITS_REPORT" != list ] || exit 0
if [ "$failed" -ne 0 ]; then
  echo "$advice"
  exit 1
fi
if [ -s "$ONE/over" ]; then
  echo "no test is over the line where its time blocks; the warnings above are over their limit."
else
  echo "every test is inside the ${LIMIT} s budget or on the allowlist."
fi
