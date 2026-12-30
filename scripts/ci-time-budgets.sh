#!/usr/bin/env bash
#
# The Test shards' time budgets, beyond the one for a single test
# (scripts/ci-slow-tests.sh). Each gate reads timings a shard recorded, never
# a job's wall clock, so a given set of artifacts always gets the same answer.
# The numbers are in .config/ci-budgets.txt; docs/testing-ci.md ("Keeping
# tests short") says what each gate is for and how to fix a red one.
#
#   ./scripts/ci-time-budgets.sh target <pass-1.tests> <pass-2.tests>
#       Each integration target's tests, their own times in its faster pass,
#       doubled and divided by its calibration (below), held to the `target`
#       budget, or to twice its `@target` line in .config/slow-tests.txt; the
#       slower pass alone is held to the same limit.
#   ./scripts/ci-time-budgets.sh shard <dir> <shard number>
#       One shard's own work: both integration passes, the first of which
#       builds and links its test binaries, with each target divided by its
#       calibration and the building as measured, against its `shard<N>`
#       budget, or `shard` when it has none, which warns; and its wall seconds
#       held to `shard_wall`, which fails, but for a shard that restored no
#       exact cache.
#   ./scripts/ci-time-budgets.sh drift <dir>...
#       Every shard's targets, twice the faster pass divided by the
#       calibration, against their weights in .config/ci-test-weights.txt,
#       by the `drift` factor. Warns, never fails.
#   ./scripts/ci-time-budgets.sh suite <dir>...
#       Every shard's test time, both passes, each target divided by its
#       calibration and added up: over the last `suite` baseline plus
#       `suite_tolerance` percent warns, over `suite_cap` fails.
#   ./scripts/ci-time-budgets.sh summary <dir>...
#       A Markdown table of the shards and the suite against their budgets,
#       for the job summary. Never fails on a budget.
#   ./scripts/ci-time-budgets.sh calibration <dir>
#       Each target's calibration in one shard, for scripts/ci-slow-tests.sh.
#   ./scripts/ci-time-budgets.sh fit <dir>...
#       The scale column of .config/ci-test-weights.txt, from many shards.
#   ./scripts/ci-time-budgets.sh over <dir> <shard number>
#       The targets whose tests or total would fail the run on the only pass
#       of one shard, one a line, for scripts/ci-rerun-over-budget.sh; every
#       target when the shard is over `shard_wall`. A warning lists nothing.
#   ./scripts/ci-time-budgets.sh values <dir>...
#       Every value the gates measured of one run beside its limit, for
#       scripts/ci-time-issues.sh.
#   ./scripts/ci-time-budgets.sh number <name>
#       One number of the budgets file, for scripts/ci-slow-tests.sh.
#   ./scripts/ci-time-budgets.sh two-passes <dir> <out>
#       The two passes the gates read of a shard that ran one (below), written
#       to the directory <out>, for scripts/ci-slow-tests.sh.
#
# ONE PASS (B575bx). On most pull requests a shard runs its tests once
# (docs/testing-ci.md, "What a pull request may skip"). Its timings then hold a
# `passes.txt` of 1, and nothing else puts a gate in this mode: without the
# file, or with a 2 in it, a missing second pass fails as it always did. The
# single pass counts twice, under the same limits. A target it left over a
# budget was run again on the same database (`again.list` names them,
# `again.txt` and `again.tests` have their times), and that run is its second
# pass, so it is judged by the faster of the two like every target on `main`.
# `two_passes` builds that second pass, and every gate reads the result as it
# reads a shard that ran both. When every target ran again, that run is a second
# pass whole, and `again.time` is its time. The suite gate runs after the shards,
# with no database to run anything again on, and holds the same ceiling.
#
# The calibration of a target is `1 - scale + scale * index`: the index is
# the shard's runner index, the median of measured time over weight of its
# targets that carry no scale; the scale, the optional third column of a
# target's weight (0 to under 0.8, none meaning 1), is the part of its time
# that moves with the runner. A target that waits on its own timers has
# scale 0 and is taken as measured.
#
# A <dir> is one shard's `test-timings-shard-N` artifact (or its
# target/ci-timings): `pass-N.txt` from scripts/ci-test-shard.sh's
# TIMINGS_FILE, `pass-N.time` from its PASS_TIME_FILE, and `cache-hit.txt`,
# rust-cache's `cache-hit` output, written by the Test job. A report that is
# missing or empty fails every gate that reads it: a budget checked against
# nothing would pass for ever.
#
# TWO LINES (B575ch). Over a limit a gate warns, and only over a blocking line,
# further up, does it fail: a target at `target_block` times its limit, or at
# `own_tolerance` percent over it when this change touches the target's file
# (scripts/ci-time-limits.sh); a shard at `shard_wall`; the suite at
# `suite_cap`; the drift never. The rule is the same on a pull request, on
# `main` and on a dispatched run. What cannot be read fails, as ever.
#
# Free of bash-4isms, like scripts/ci-test-shard.sh, so it runs on macOS.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BUDGETS="${BUDGETS:-$ROOT/.config/ci-budgets.txt}"
ALLOW="${ALLOW:-$ROOT/.config/slow-tests.txt}"
WEIGHTS="${WEIGHTS:-$ROOT/.config/ci-test-weights.txt}"

# shellcheck source=scripts/ci-time-limits.sh
. "$ROOT/scripts/ci-time-limits.sh"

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

# raw_dir <path>: a downloaded artifact keeps target/'s layout when it holds the
# JUnit report too (shards 1 and 2), so its timings are one level down.
raw_dir() { if [ -d "$1/ci-timings" ]; then echo "$1/ci-timings"; else echo "$1"; fi; }

# one_pass <timings directory>: whether the shard ran one pass by the rule.
one_pass() {
  local v
  [ -e "$1/passes.txt" ] || return 1
  v=$(cat "$1/passes.txt")
  case "$v" in
    1) return 0 ;;
    2) return 1 ;;
    *) die "report $1/passes.txt holds '$v', not 1 or 2" ;;
  esac
}

# two_passes <timings directory> <out>: the shard's two passes in <out>, the
# second being the first again but for the targets in `again.list`, whose lines
# are those of their second run. A shard that says one pass and holds a second,
# or that never settled what to run again, is refused. `none` as a third
# argument is for `over`, which is what settles it.
two_passes() {
  local d=$1 o=$2 f again="$1/again.list"
  for f in pass-2.txt pass-2.tests pass-2.time; do
    [ ! -e "$d/$f" ] || die "report $d/passes.txt says one pass, but there is a $f"
  done
  need "$d/pass-1.txt" "$d/pass-1.time"
  seconds "$d/pass-1.time" > /dev/null || exit 1
  per_target "$d/pass-1.txt" > /dev/null || exit 1
  if [ "${3:-}" = none ]; then
    again=/dev/null
  else
    [ -f "$again" ] || die "report $again is missing: what the only pass left over a budget was not run again"
    [ ! -s "$again" ] || need "$d/again.txt" "$d/again.tests"
  fi
  mkdir -p "$o"
  for f in pass-1.txt pass-1.tests pass-1.time cache-hit.txt; do
    if [ -e "$d/$f" ]; then cp "$d/$f" "$o/$f"; fi
  done
  for f in txt tests; do
    [ -e "$d/pass-1.$f" ] || continue
    if [ ! -s "$again" ]; then cp "$d/pass-1.$f" "$o/pass-2.$f"; continue; fi
    per_target "$d/again.$f" > /dev/null || exit 1
    awk -v list="$again" -v name="$d/again.$f" '
      BEGIN { while ((getline line < list) > 0) if (line != "") want[line] = 1 }
      FILENAME == name { if ($1 in want) { got[$1] = 1; print } next }
      NF { had[$1] = 1; if (!($1 in want)) print }
      # A target with no tests has a time of its own and none of a test.
      END { for (k in want) if ((k in had) && !(k in got)) { printf "::error::report %s has no time for %s, which was to run again\n", name, k > "/dev/stderr"; exit 1 } }' \
      "$d/pass-1.$f" "$d/again.$f" > "$o/pass-2.$f" || exit 1
  done
  # Every target ran again: the seconds that run took, as they were.
  if awk -v list="$again" '
    BEGIN { while ((getline line < list) > 0) want[line] = 1 }
    NF && !($1 in want) { exit 1 }' "$d/pass-1.txt"; then
    seconds "$d/again.time" > /dev/null || exit 1
    cp "$d/again.time" "$o/pass-2.time"
    return
  fi
  # Else what is not a target's own time, as in the first pass, and each target's.
  awk -v out="$o/pass-2.txt" -v first="$d/pass-1.txt" '
    BEGIN {
      while ((getline line < out) > 0) { n = split(line, c, " "); b += c[n] }
      while ((getline line < first) > 0) { n = split(line, c, " "); a += c[n] }
    }
    NR == 1 { t = $1 - a + b; if (t < 0) t = 0; printf "%.3f\n", t }' "$d/pass-1.time" > "$o/pass-2.time"
}

# dir <path>: the directory with the two passes the gates read of a shard.
dir() {
  local d o
  d=$(raw_dir "$1")
  if one_pass "$d"; then
    o=$(mktemp -d "$TMP/two.XXXXXX")
    two_passes "$d" "$o" || exit 1
    echo "$o"
  else
    echo "$d"
  fi
}

# both_passes <dir>...: only shards that ran both, for the weights.
both_passes() {
  local d
  for d in "$@"; do
    if one_pass "$(raw_dir "$d")"; then die "$d holds one pass; the weights come from runs of both"; fi
  done
}

# note_one_pass <dir>: says what a shard of one pass is judged by.
note_one_pass() {
  local d
  d=$(raw_dir "$1")
  one_pass "$d" || return 0
  echo "one pass, counted twice$(awk 'NF { s = s (s == "" ? "" : ", ") $1 } END { if (s != "") printf "; run again and judged by the faster run: %s", s }' "$d/again.list")"
}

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

# measure <dir>: what the gates read of one shard, written to $TMP/measure,
# one `<target> <both passes> <twice the faster pass> <calibration>` line a
# target, and to stdout `<index> <targets indexed>`.
#
# THE CALIBRATION. A target's measured seconds divided by its calibration
# are what it would take on the runner the weights were measured on (index
# 1). GitHub's runners come in two kinds about 30% apart, and a runner's
# neighbours slow it further, so wall seconds compared with a fixed number
# judge the runner; divided, they judge the code.
#
# The runner index is how fast this runner ran its targets: the median, over
# the shard's targets weighted at `index_min` seconds or more and with no
# scale in .config/ci-test-weights.txt, of measured time (both passes) over
# weight. On a runner a tenth slower each of those targets takes about a
# tenth longer and the index is about 1.1; a pull request that slows one
# target, or adds one, moves the median of some forty by nothing. With fewer
# than five such targets the index is 1, unmeasured.
#
# A target's calibration is `1 - scale + scale * index`. Its scale, the
# third column of its line in the weights file (1 when there is none), is the
# part of its time that moves with the runner: a target that mostly waits on
# its own sleeps and timeouts (redis_stuck_test's, performance_test's) takes
# as long on a fast runner as on a slow one, and divided by the whole index
# it read up to half again too high on the fast kind; that was most of the
# noise left in the suite gate after B488 (B575a,
# docs/design/ci-flakes-2026-12/gate-inputs.md). `fit` below measures the
# scales; only targets under 0.8 carry one, and they are left out of the
# index, which is then measured on targets that move with the runner.
#
# Twice the faster pass: the two passes run the same targets on the same
# runner minutes apart, so a pass that a neighbour, a lock wait or a one off
# timeout slowed is the slower of the two; the faster one is what the code
# costs. A target slower on every pass is slower in this too. A target that
# only one report holds counts that pass twice.
measure() {
  local d=$1 min
  min=$(budget index_min) || exit 1
  [ -r "$WEIGHTS" ] || die "cannot read the target weights file $WEIGHTS"
  need "$d/pass-1.txt" "$d/pass-2.txt"
  per_target "$d/pass-1.txt" > /dev/null || exit 1
  per_target "$d/pass-2.txt" > /dev/null || exit 1
  awk -v wf="$WEIGHTS" -v min="$min" -v out="$TMP/measure" '
    BEGIN {
      while ((getline line < wf) > 0) {
        sub(/#.*/, "", line)
        if (line !~ /[^ \t]/) continue
        n = split(line, c, " ")
        if (c[1] ~ /^@/) continue
        w[c[1]] = c[2] + 0
        if (n >= 3) {
          # `fit` writes scales under 0.8 only; a higher one would take a
          # target that moves with the runner out of the index for nothing.
          if (c[3] !~ /^[0-9]+(\.[0-9]+)?$/ || c[3] + 0 >= 0.8) { printf "::error::the scale of %s in the weights file must be a number from 0 to under 0.8, as scripts/ci-time-budgets.sh fit writes it: %s\n", c[1], c[3] > "/dev/stderr"; bad = 1; exit 1 }
          sc[c[1]] = c[3] + 0
        }
      }
    }
    NF >= 2 { t[$1] += $NF; if (FILENAME ~ /pass-1\.txt$/) a[$1] += $NF; else b[$1] += $NF }
    END {
      if (bad) exit 1
      for (k in t) {
        if ((k in a) && (k in b)) f2 = 2 * (a[k] < b[k] ? a[k] : b[k]); else f2 = 2 * t[k]
        all[k] = t[k]; fast[k] = f2
        if ((k in w) && w[k] >= min && !(k in sc)) r[++nr] = t[k] / w[k]
      }
      # an insertion sort: few dozen values, and BSD awk has no asort
      for (i = 2; i <= nr; i++) { v = r[i]; for (j = i - 1; j >= 1 && r[j] > v; j--) r[j + 1] = r[j]; r[j + 1] = v }
      if (nr < 5) idx = 1
      else if (nr % 2) idx = r[(nr + 1) / 2]
      else idx = (r[nr / 2] + r[nr / 2 + 1]) / 2
      for (k in t) {
        s = (k in sc) ? sc[k] : 1
        printf "%s %.3f %.3f %.6f\n", k, all[k], fast[k], 1 - s + s * idx > out
      }
      printf "%.3f %d\n", idx, nr
    }' "$d/pass-1.txt" "$d/pass-2.txt"
}

# runner <dir>: `<test seconds> <index> <normalized seconds> <targets indexed>`
# for one shard. Its test time is every target's time over both passes; the
# normalized seconds are each target's divided by its calibration (measure,
# above): what the shard's tests would have taken on the weights' runner.
runner() {
  local d=$1 m
  m=$(measure "$d") || exit 1
  awk -v m="$m" '{ total += $2; norm += $2 / $4 } END { split(m, f, " "); printf "%.1f %.3f %.1f %d\n", total, f[1], norm, f[2] }' "$TMP/measure"
}

# calibration <dir>: `<target> <calibration>` for each target the shard ran,
# for scripts/ci-slow-tests.sh, which divides a test's time by its target's.
cmd_calibration() {
  [ "$#" -eq 1 ] || die "usage: $0 calibration <dir>"
  local d
  d=$(dir "$1") || exit 1
  measure "$d" > /dev/null || exit 1
  awk '{ print $1, $4 }' "$TMP/measure"
}

# calib_for <report>...: the calibration of each target (measure, above) to
# $TMP/calib when every report is a `pass-N.tests` beside the shard's
# `pass-1.txt` and `pass-2.txt`, as in CI; otherwise an empty file, and every
# target's calibration is 1.
calib_for() {
  local d="" f
  : > "$TMP/calib"
  for f in "$@"; do
    case "$f" in */pass-[0-9]*.tests) ;; *) return 0 ;; esac
    if [ -z "$d" ]; then d=$(dirname "$f"); elif [ "$d" != "$(dirname "$f")" ]; then return 0; fi
  done
  [ -n "$d" ] && [ -s "$d/pass-1.txt" ] && [ -s "$d/pass-2.txt" ] || return 0
  measure "$d" > "$TMP/calib.index" || exit 1
  awk '{ print $1, $4 }' "$TMP/measure" > "$TMP/calib"
}

cmd_target() {
  [ "$#" -gt 0 ] || die "usage: $0 target <pass-N.tests>..."
  local limit f d="" o="" n=0 reports
  limit=$(budget target)
  # A shard's own reports, where it ran one pass: the two its gates read.
  for f in "$@"; do
    case "$f" in */pass-[0-9]*.tests) d=$(dirname "$f"); break ;; esac
  done
  if [ -n "$d" ] && one_pass "$d"; then
    o=$(dir "$d") || exit 1
    note_one_pass "$d"
    reports=("$o/pass-1.tests" "$o/pass-2.tests")
    set -- "${reports[@]}"
  fi
  # Each report's own sum per target: `<report number> <seconds> <target>`.
  : > "$TMP/each"
  for f in "$@"; do
    n=$((n + 1))
    per_target "$f" > "$TMP/one" || exit 1
    awk -v n="$n" '{ print n, $1, $2 }' "$TMP/one" >> "$TMP/each"
  done
  calib_for "$@"
  if [ -s "$TMP/calib" ]; then
    echo "runner index $(awk '{ print $1 }' "$TMP/calib.index"); each target's test time is divided by its calibration (docs/testing-ci.md)"
  fi
  # A target's test time is its faster report's, times the number of reports
  # (twice the faster pass: see measure), divided by its calibration.
  awk -v n="$n" -v cf="$TMP/calib" '
    BEGIN { while ((getline line < cf) > 0) { split(line, c, " "); cal[c[1]] = c[2] + 0 } }
    { if (!($3 in lo) || $2 < lo[$3]) lo[$3] = $2; if (!($3 in up) || $2 > up[$3]) up[$3] = $2; sum[$3] += $2; cnt[$3]++ }
    END {
      for (k in lo) {
        cf1 = ((k in cal) && cal[k] > 0) ? cal[k] : 1
        v = (cnt[k] == n) ? n * lo[k] : sum[k] * n / cnt[k]
        printf "%.3f %s %.3f\n", v / cf1, k, up[k] / cf1
      }
    }' "$TMP/each" | sort -k1,1 -rn -k2,2 > "$TMP/targets"
  echo "targets with the most test time, $n times the faster report:"
  awk 'NR <= 10 { printf "  %8.1f s  %s\n", $1, $2 }' "$TMP/targets"
  # Allowlist lines for a target: `@target <package>::<target> | <seconds> | <reason>`.
  # One line a target over its limit, for `judge`, and a malformed line as an
  # error of its own.
  local factor own rc=0
  factor=$(budget target_block); own=$(budget own_tolerance)
  rm -f "$TMP/malformed"
  awk -v OFS='\t' -v limit="$limit" -v allow="$ALLOW" -v block="$factor" -v bad="$TMP/malformed" -v every="$TMP/target-values" '
    BEGIN {
      while ((getline line < allow) > 0) {
        if (line !~ /^[ \t]*@target[ \t]/) continue
        n = split(line, f, "|")
        name = f[1]; sub(/^[ \t]*@target[ \t]+/, "", name); gsub(/[ \t]+$/, "", name)
        reason = f[3]; gsub(/^[ \t]+|[ \t]+$/, "", reason)
        if (n < 3 || name == "" || f[2] + 0 <= 0 || reason == "") { printf "malformed @target line in .config/slow-tests.txt (want @target name | seconds | reason): %s\n", line > bad; continue }
        rec[name] = f[2] + 0
      }
    }
    {
      # The faster pass, doubled, against the budget; and the slower pass on
      # its own against the same number: one pass costing what both may
      # (a target that slows on a database used once, say) counts too.
      # One line a target, for the worse of the two.
      l = ($2 in rec) ? 2 * rec[$2] : limit
      print "target", $2, ($3 > $1 ? $3 : $1), l > every
      if ($1 <= l && $3 <= l) next
      slow = ($3 > $1); v = slow ? $3 : $1
      did = sprintf("took %.1f s of test time %s", v, slow ? "in its slower pass alone" : "over both passes")
      if ($2 in rec) {
        did = did sprintf(", over twice the %.1f s its @target line in .config/slow-tests.txt records%s", rec[$2], slow ? " for both" : "")
        todo = "write its new time and reason there"; why = "<reason>"
      } else {
        did = did sprintf(", over the %s s target budget%s (.config/ci-budgets.txt)", limit, slow ? " for both" : "")
        todo = "add to .config/slow-tests.txt"; why = "<why it cannot be faster>"
      }
      print $2, v, l, l * block, did, sprintf("Make it faster, or %s: @target %s | %.1f | %s", todo, $2, slow ? 2 * v : v, why)
    }' "$TMP/targets" > "$TMP/over-limit"
  if [ -s "$TMP/malformed" ]; then sed 's/^/::error::/' "$TMP/malformed"; rc=1; fi
  # `values` wants the times alone: a malformed line is still an error.
  [ "$OVER" != values ] || return "$rc"
  judge "$TMP/over-limit" "$own" || rc=1
  [ -z "$OVER" ] || return 0
  [ "$rc" -eq 0 ] || exit 1
  if [ -s "$TMP/over-limit" ]; then
    echo "no target is over the line where its time blocks; the warnings above are over their limit."
  else
    echo "every target is inside the ${limit} s target budget or its @target line."
  fi
}

# shard_work <dir>: `<wall seconds> <normalized seconds> <building seconds>
# <index> <targets' normalized seconds>` of one shard's two integration
# passes. The wall seconds are pass-1.time and pass-2.time. The normalized
# seconds count each target's time over both passes divided by its
# calibration (measure), and the time that is not a target's own (building
# and linking in the first pass, the script's setup in both) as it was:
# building took the same on both kinds of runner (356 and 350 s on
# indexes 0.75 and 1.11, run 47707548921), so dividing it by an index
# measured on the tests would put the noise back. A cold cache changes the
# building, which is why such a shard is reported and not failed.
shard_work() {
  local d=$1 p1 p2 m
  p1=$(seconds "$d/pass-1.time") || exit 1
  p2=$(seconds "$d/pass-2.time") || exit 1
  m=$(measure "$d") || exit 1
  awk -v p1="$p1" -v p2="$p2" -v m="$m" -v f1="$d/pass-1.txt" '
    BEGIN { while ((getline line < f1) > 0) { n = split(line, c, " "); if (n >= 2) t1 += c[n] } }
    { tests += $2 / $4; wall += $2 }
    END {
      split(m, f, " "); idx = f[1]
      build = p1 - t1; if (build < 0) build = 0
      other = p1 + p2 - wall; if (other < 0) other = 0
      printf "%d %d %d %.3f %d\n", p1 + p2 + 0.5, other + tests + 0.5, build + 0.5, idx, tests + 0.5
    }' "$TMP/measure"
}

cmd_shard() {
  [ "$#" -eq 2 ] || die "usage: $0 shard <dir> <shard number>"
  local d limit p1 p2 sw wall total build idx tests
  d=$(dir "$1") || exit 1
  limit=$(shard_budget "$2")
  p1=$(seconds "$d/pass-1.time"); p2=$(seconds "$d/pass-2.time")
  sw=$(shard_work "$d") || exit 1
  read -r wall total build idx tests <<EOF
$sw
EOF
  per_target "$d/pass-1.txt" "$d/pass-2.txt" > "$TMP/targets"
  echo "this shard's own work: ${total} s normalized against shard $2's ${limit} s budget (.config/ci-budgets.txt); ${wall} s of wall time on a runner of index ${idx}"
  note_one_pass "$1"
  # The rest of the pass is mostly building and linking, plus the script's
  # few seconds of `cargo metadata` and partitioning.
  echo "  pass 1: ${p1} s, of which ${build} s building, linking and setting up"
  echo "  pass 2: ${p2} s"
  echo "  normalized: the time that is not a target's own, as measured, plus ${tests} s of targets, each divided by its calibration"
  echo "its ten most expensive targets, both passes, in wall time:"
  awk 'NR <= 10 { printf "  %8.1f s  %s\n", $1, $2 }' "$TMP/targets"
  # The wall ceiling: whatever the runner, the passes must leave the setup
  # and the unit step their minutes before the job's 30 minute cancel. A
  # change that slows every test by one factor raises the index with it and
  # reads as a slow runner above; here it is wall time.
  local wl
  wl=$(budget shard_wall)
  echo "  wall time ${wall} s against the ${wl} s wall ceiling (shard_wall)"
  if [ "$wall" -gt "${wl%.*}" ]; then
    local wmsg="this shard's integration passes took ${wall} s of wall time, over the ${wl} s wall ceiling in .config/ci-budgets.txt (\`shard_wall\`), which keeps them inside the Test job's 30 minute cancel on any runner. Make the targets at the top faster"
    if ! cache_hit "$d"; then
      echo "::warning::$wmsg. Not failed: this shard restored no exact cache, so its build is not comparable."
    else
      echo "::error::$wmsg."
      exit 1
    fi
  fi
  if [ "$total" -le "${limit%.*}" ]; then
    echo "inside the shard budget."
    return
  fi
  local msg="this shard spent ${total} s normalized in its integration passes, over shard $2's ${limit} s budget in .config/ci-budgets.txt (the table above says where). It blocks only over the ${wl} s of wall time. Make the targets at the top faster; or, if the other shards have room, check the main weights refresh pull request (docs/testing-ci.md, Remeasuring) so the partition moves targets off this one"
  # Read whichever way it goes: a cache result nobody can read is a broken
  # report, not a slow shard.
  if ! cache_hit "$d"; then
    msg="$msg. This shard restored no exact cache, so its build is not comparable"
  fi
  time_warn "$msg."
}

cmd_drift() {
  [ "$#" -gt 0 ] || die "usage: $0 drift <dir>..."
  local factor d out
  factor=$(budget drift)
  [ -r "$WEIGHTS" ] || die "cannot read the target weights file $WEIGHTS"
  # Each target, twice its faster pass, divided by its calibration (see
  # measure), so it is compared with its weight on the weights' own scale,
  # not stretched by the runner it drew or by one slow pass.
  : > "$TMP/drift"
  for d in "$@"; do
    d=$(dir "$d") || exit 1
    measure "$d" > /dev/null || exit 1
    awk '{ printf "%.3f %s\n", $3 / $4, $1 }' "$TMP/measure" >> "$TMP/drift"
  done
  awk '{ s[$2] += $1 } END { for (k in s) printf "%.3f %s\n", s[k], k }' "$TMP/drift" | sort -k1,1 -rn -k2,2 > "$TMP/targets"
  out=$(awk -v f="$factor" -v wf="$WEIGHTS" '
    BEGIN {
      dflt = 10
      while ((getline line < wf) > 0) {
        sub(/#.*/, "", line)
        if (line !~ /[^ \t]/) continue
        n = split(line, c, " ")
        if (c[1] == "@default") dflt = c[2] + 0
        else if (c[1] !~ /^@/) { w[c[1]] = c[2] + 0; if (n >= 3) sc[c[1]] = " " c[3] }
      }
    }
    {
      m = $1; k = $2
      if (!(k in w)) {
        printf "::notice::%s measured %.1f s (calibrated), scheduled at @default (%s) until the main refresh.\n", k, m, dflt > "/dev/stderr"
        next
      }
      x = w[k]
      # Within @default seconds of its weight, a target is close enough: the
      # partition cannot place a few seconds better.
      if (m - x <= dflt && x - m <= dflt) next
      if (m > f * x || x > f * m)
        printf "%s measured %.1f s (twice its faster pass, calibrated), against its weight of %s in .config/ci-test-weights.txt, more than %s times off. Investigate the timing change or check the main refresh pull request. Main refresh candidate: %s %.1f%s\n", k, m, x, f, k, m, sc[k]
    }' "$TMP/targets")
  if [ -n "$out" ]; then
    # Only ever a warning: it says the partition is stale, not that a test is
    # slow, and the main refresh is what puts it right.
    while IFS= read -r line; do time_warn "$line"; done <<EOF
$out
EOF
    echo "The partition schedules targets by these weights: check the main refresh (docs/testing-ci.md, Remeasuring)."
    return
  fi
  echo "every listed target is within ${factor} times its weight in .config/ci-test-weights.txt."
}

cmd_suite() {
  [ "$#" -gt 0 ] || die "usage: $0 suite <dir>..."
  local base tol cap d r total=0 wall=0 n=0 ceiling pct
  base=$(baseline); tol=$(budget suite_tolerance); cap=$(budget suite_cap)
  echo "each shard's test time over both passes, and its runner index against .config/ci-test-weights.txt:"
  for d in "$@"; do
    n=$((n + 1))
    note_one_pass "$d" | sed "s/^/  shard $n ran /"
    d=$(dir "$d") || exit 1
    r=$(runner "$d") || exit 1
    wall=$((wall + $(work "$d")))
    total=$(awk -v a="$total" -v b="$(echo "$r" | awk '{ print $3 }')" 'BEGIN { printf "%.1f", a + b }')
    echo "$r" | awk -v n="$n" '{ printf "  shard %d: %.0f s of tests, runner index %.3f (from %d targets), %.0f s normalized\n", n, $1, $2, $4, $3 }'
  done
  total=$(awk -v t="$total" 'BEGIN { printf "%d", t + 0.5 }')
  ceiling=$(awk -v b="$base" -v t="$tol" 'BEGIN { printf "%d", b * (1 + t / 100) }')
  pct=$(awk -v a="$total" -v b="$base" 'BEGIN { printf "%+.1f", (a - b) * 100 / b }')
  echo "the suite: ${total} s of normalized test time over $# shard(s), ${pct}% against the ${base} s baseline (warns over ${ceiling} s, ${tol}% over; fails over the ${cap} s cap); its integration passes took ${wall} s of wall time"
  if [ "$total" -gt "${cap%.*}" ]; then
    echo "::error::the suite's tests took ${total} s of normalized test time, over the ${cap} s cap in .config/ci-budgets.txt (\`suite_cap\`), which no pull request raises to get itself merged. Make tests faster: docs/testing-ci.md, \"Fixing a red gate\". An agent that cannot stops and asks; it never raises the cap or writes the owner's approval on its own."
    exit 1
  fi
  if [ "$total" -gt "$ceiling" ]; then
    time_warn "the suite's tests took ${total} s of normalized test time, ${pct}% over the ${base} s baseline in .config/ci-budgets.txt. It blocks only over the ${cap} s cap; the time left to it is every pull request's."
    return
  fi
  if [ "$total" -lt "$base" ]; then
    echo "under the baseline: a pull request that made the tests faster may lower it with a new line, suite ${total} | <date and run>: <what got faster>"
  fi
}

# values <dir>...: what the gates measured of one run, every value beside its
# limit, tab separated, for the growth issues (scripts/ci-time-issues.sh):
#   target <name> <seconds> <limit>   its tests' own times, as the target gate:
#                                     both passes, or the slower alone if more
#   test <name> <seconds> <limit>     its faster pass, as the slow test gate
#   cost <target> <seconds>           its part of the suite's total
#   suite suite <seconds> <limit>     the total, and where the gate warns
# Over a limit is no failure here; a report that cannot be read is.
cmd_values() {
  [ "$#" -gt 0 ] || die "usage: $0 values <dir>..."
  local d base tol
  both_passes "$@"
  base=$(baseline); tol=$(budget suite_tolerance)
  OVER=values
  : > "$TMP/costs"
  for d in "$@"; do
    d=$(raw_dir "$d")
    # A shard's own list each time: cmd_target writes it whole.
    cmd_target "$d/pass-1.tests" "$d/pass-2.tests" > "$TMP/values.out" || { cat "$TMP/values.out" >&2; exit 1; }
    cat "$TMP/target-values"
    OVER_BUDGET=values "$ROOT/scripts/ci-slow-tests.sh" "$d/pass-1.tests" "$d/pass-2.tests" > "$TMP/values.out" \
      || { cat "$TMP/values.out" >&2; exit 1; }
    awk -F '\t' '$1 == "test" && NF == 4' "$TMP/values.out"
    measure "$d" > /dev/null || exit 1
    awk -v OFS='\t' '{ print "cost", $1, sprintf("%.3f", $2 / $4) }' "$TMP/measure" >> "$TMP/costs"
  done
  cat "$TMP/costs"
  awk -F '\t' -v OFS='\t' -v b="$base" -v t="$tol" '{ s += $3 } END { print "suite", "suite", sprintf("%.1f", s), sprintf("%.1f", b * (1 + t / 100)) }' "$TMP/costs"
}

cmd_summary() {
  [ "$#" -gt 0 ] || die "usage: $0 summary <dir>... (shard 1 first)"
  local limit base tol cap wall=0 norm=0 d n=0 hit r sw ones=""
  base=$(baseline); tol=$(budget suite_tolerance); cap=$(budget suite_cap)
  echo "### Test shard time budgets"
  echo
  echo "Each shard's two integration passes (building, linking and running its targets), normalized to the weights' runner, against its budget, and its tests' time divided by each target's calibration (\`.config/ci-budgets.txt\`, docs/testing-ci.md)."
  echo
  echo "| Shard | Own work, normalized | Wall | Budget | Used | Exact cache | Test time | Runner index | Normalized |"
  echo "| --- | --- | --- | --- | --- | --- | --- | --- | --- |"
  for d in "$@"; do
    n=$((n + 1))
    limit=$(shard_budget "$n")
    ones="$ones$(note_one_pass "$d" | sed "s/^/- Shard $n ran /")
"
    d=$(dir "$d") || exit 1
    sw=$(shard_work "$d") || exit 1
    r=$(runner "$d") || exit 1
    wall=$((wall + $(echo "$sw" | awk '{ print $1 }')))
    norm=$(awk -v a="$norm" -v b="$(echo "$r" | awk '{ print $3 }')" 'BEGIN { printf "%.1f", a + b }')
    if cache_hit "$d"; then hit=yes; else hit=no; fi
    echo "$r" | awk -v n="$n" -v sw="$sw" -v l="$limit" -v h="$hit" '{ split(sw, s, " "); printf "| %d | %d s | %d s | %d s | %.0f%% | %s | %.0f s | %.3f | %.0f s |\n", n, s[2], s[1], l, s[2] * 100 / l, h, $1, $2, $3 }'
  done
  awk -v t="$wall" -v nm="$norm" -v b="$base" -v tol="$tol" -v cap="$cap" 'BEGIN {
    printf "| All | | %d s | | | | | | %.0f s: %+.1f%% against the %d s baseline, warns over %d s, fails over %d s |\n", t, nm, (nm - b) * 100 / b, b, b * (1 + tol / 100), cap }'
  ones=$(printf '%s' "$ones" | sed '/^$/d')
  if [ -n "$ones" ]; then printf '\n%s\n' "$ones"; fi
}

# fit <dir>...: each target's scale (measure, above), from many shards'
# timings: for every target in eight or more of them, the straight line
# through its measured time over weight against its shard's runner index,
# `a + b * index`, gives the part that moves with the runner, b / (a + b).
# Prints the weights file's lines for the targets under 0.8, rounded to a
# tenth, the ones that carry a scale; docs/testing-ci.md (Remeasuring) says
# when to run it. The index is the one the gates use, so a target already
# scaled stays out of it.
cmd_fit() {
  [ "$#" -gt 0 ] || die "usage: $0 fit <dir>..."
  local d m
  both_passes "$@"
  : > "$TMP/points"
  for d in "$@"; do
    d=$(dir "$d") || exit 1
    m=$(measure "$d") || exit 1
    awk -v i="${m%% *}" '{ print $1, i, $2 }' "$TMP/measure" >> "$TMP/points"
  done
  awk -v wf="$WEIGHTS" '
    BEGIN {
      while ((getline line < wf) > 0) {
        sub(/#.*/, "", line)
        if (line !~ /[^ \t]/) continue
        split(line, c, " ")
        if (c[1] !~ /^@/) w[c[1]] = c[2] + 0
      }
    }
    ($1 in w) && w[$1] > 0 { k = $1; x = $2; y = $3 / w[k]; n[k]++; sx[k] += x; sy[k] += y; sxx[k] += x * x; sxy[k] += x * y }
    END {
      for (k in n) {
        if (n[k] < 8) continue
        vx = sxx[k] - sx[k] * sx[k] / n[k]
        if (vx <= 0) continue
        b = (sxy[k] - sx[k] * sy[k] / n[k]) / vx
        a = (sy[k] - b * sx[k]) / n[k]
        f = (a + b > 0) ? b / (a + b) : 1
        if (f < 0) f = 0
        if (f > 1) f = 1
        f = int(f * 10 + 0.5) / 10
        if (f < 0.8) printf "%s %s %.1f\n", k, w[k], f
      }
    }' "$TMP/points" | sort
}

# over <dir> <shard number>: the targets a gate would fail on the shard's only pass. The gates
# run as they are, with OVER set so that being over is their output and not
# their failure; anything else that stops one still fails here. Each error of
# theirs starts with the target it is about, and one that names no target of
# the shard fails here too, so a reworded error cannot lose a run.
cmd_over() {
  [ "$#" -eq 2 ] || die "usage: $0 over <dir> <shard number>"
  local d o
  d=$(raw_dir "$1")
  one_pass "$d" || die "$1 does not say one pass (passes.txt)"
  o=$TMP/only
  two_passes "$d" "$o" none || exit 1
  # Too much wall time for the shard is no one target's doing: a whole second
  # pass then, as on `main`.
  if ! (LIMITS_REPORT=list; cmd_shard "$o" "$2") > "$TMP/over.shard" 2>&1; then
    awk 'NF { print $1 }' "$o/pass-1.txt" | sort -u
    return
  fi
  OVER=1
  LIMITS_REPORT=list
  cmd_target "$o/pass-1.tests" "$o/pass-2.tests" > "$TMP/over.target"
  OVER_BUDGET=report "$ROOT/scripts/ci-slow-tests.sh" "$o/pass-1.tests" "$o/pass-2.tests" > "$TMP/over.slow"
  awk -v first="$o/pass-1.txt" '
    BEGIN { while ((getline line < first) > 0) { split(line, c, " "); ran[c[1]] = 1 } }
    !sub(/^::error::/, "") { next }
    ($1 in ran) { print $1; next }
    { print "::error::" $0 > "/dev/stderr"; bad = 1 }
    END { exit bad }' "$TMP/over.target" "$TMP/over.slow" | sort -u
}

[ "$#" -ge 1 ] || { sed -n '3,49p' "$0" >&2; exit 2; }
OVER=""
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
# Both for ci-time-limits.sh.
# shellcheck disable=SC2034
LIMITS_TMP=$TMP LIMITS_REPORT=""
sub=$1; shift
case "$sub" in
  samples)
    both_passes "$@"
    for shard in "$@"; do
      measure "$(raw_dir "$shard")" > /dev/null
      awk '{ printf "%s %.9f\n", $1, $2 / $4 }' "$TMP/measure"
    done ;;
  target) cmd_target "$@" ;;
  shard) cmd_shard "$@" ;;
  drift) cmd_drift "$@" ;;
  suite) cmd_suite "$@" ;;
  summary) cmd_summary "$@" ;;
  calibration) cmd_calibration "$@" ;;
  fit) cmd_fit "$@" ;;
  over) cmd_over "$@" ;;
  values) cmd_values "$@" ;;
  number)
    [ "$#" -eq 1 ] || die "usage: $0 number <name>"
    budget "$1" ;;
  two-passes)
    [ "$#" -eq 2 ] || die "usage: $0 two-passes <dir> <out>"
    two_passes "$(raw_dir "$1")" "$2" ;;
  *) echo "unknown gate: $sub (target, shard, drift, suite, summary, calibration, samples, fit, over, values, number or two-passes)" >&2; exit 2 ;;
esac
