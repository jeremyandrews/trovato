#!/usr/bin/env bash
#
# Tests for the CI scripts: scripts/ci-test-timings.awk (what each test
# and target took), scripts/ci-slow-tests.sh (the 30 s budget), the target
# checks in scripts/ci-test-shard.sh, scripts/ci-time-budgets.sh (the target,
# shard, drift and suite budgets, on a shard of one pass too), whose tests a
# change's own are (scripts/ci-time-limits.sh, ci-changed-files.sh), that no
# limit is raised (scripts/ci-check-budget-raises.sh), the lasting growth issues
# (scripts/ci-time-issues.sh), with what runs a
# target again (scripts/ci-rerun-over-budget.sh) and what decides the passes
# (scripts/ci-test-passes.sh), which themes a run checks and how they are
# reported (scripts/ci-theme-a11y-themes.sh and -result.sh), the same for the modes of the
# administration's checks (scripts/ci-admin-a11y-modes.sh and -result.sh), and
# the plugin build parity guard
# (scripts/ci-check-plugin-build-parity.sh), and BG16's two supply chain
# checks (scripts/ci-check-no-static-aws-keys.sh and
# scripts/ci-check-pinned-images.sh), the image build's dependency recipe check
# (scripts/ci-check-docker-recipe.sh), and the compose host port check
# (scripts/ci-check-host-ports.sh), the Markdown inputs check
# (scripts/ci-check-md-inputs.sh), the gha cache-to check
# (scripts/ci-check-no-gha-cache-to.sh), the pinned actions check
# (scripts/ci-check-pinned-actions.sh), the self hosted trigger check
# (scripts/ci-check-self-hosted-triggers.sh) and its actor check (crates/ci-tools,
# run as its binary), that what waits for Build tests outlasts its limit, the image contents check
# (scripts/ci-check-image-contents.sh), the Cluster job's choice of image and
# the image it assembles (scripts/ci-cluster-source.sh, ci-cluster-image.sh,
# ci-image-plugins.sh), the Rollback job's scripts (scripts/ci-build-previous.sh,
# ci-rollback-test.sh), the Docker Hub image guard
# (crates/ci-tools, run as its binary), the site manifests trigger
# check and the Flake gate's cache key check (likewise), the shared files
# warning (likewise, through scripts/changelog-check.sh), the Coverage shard script
# (scripts/ci-coverage-shard.sh) and its watchdog (scripts/ci-watchdog.sh), the Test job's step conditions, the
# test pyramid census (scripts/test-pyramid-report.sh) and the agent guide's
# docs path script (.agents/skills/writing-trovato-plugins/scripts/docs-path.sh)
# and the import memory script's database handling (scripts/import-memory.sh)
# and the bash 3.2 check (scripts/ci-check-bash32.sh), and the advisory issue
# (scripts/security-audit-issue.sh), the .pot extractor (scripts/extract-pot.pl)
# and pin bump pull request
# (scripts/advisory-pin-pr.sh), against a stand-in `gh`. Fed
# made-up cargo output, reports,
# workflows and Dockerfiles, so it needs no database and builds only the
# image guard's small binary (crates/ci-tools).
#
#   ./scripts/ci-scripts-test.sh [<file to add each group's seconds to>]
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=scripts/case-groups.sh
. "$ROOT/scripts/case-groups.sh"
WORK=$(mktemp -d)
FAILS=0
# shellcheck disable=SC2034 # case-groups.sh reads it
TIMES="${1:-}"
trap finish EXIT
# The time limits (scripts/ci-time-limits.sh) read a made up tree and a list of
# changed files that is empty unless a case says otherwise, and write to no job
# summary but a case's own.
unset GITHUB_STEP_SUMMARY GITHUB_EVENT_NAME GITHUB_REF
export TIME_LIMITS_SOURCES="$WORK/tree" TIME_LIMITS_CHANGED="$WORK/nobody-changed"
# bash 3.2 runs no EXIT trap when a signal ends it.
trap 'exit 130' INT
trap 'exit 143' TERM

pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }

# expect <name> <0|1> <command...>: the command must exit 0 (0) or not (1).
expect() {
  local name=$1 want=$2; shift 2
  if "$@" > "$WORK/out" 2>&1; then got=0; else got=1; fi
  if [ "$got" = "$want" ]; then pass "$name"; else fail "$name"; sed 's/^/     /' "$WORK/out"; fi
}

# has <name> <file> <line>: the file must contain the line exactly.
has() {
  if grep -qxF -- "$3" "$2"; then pass "$1"; else fail "$1"; echo "     wanted: $3"; sed 's/^/     got:    /' "$2"; fi
}

expect "Lean rejects zero generated cases" 1 env REQUESTED_CASES=0 python3 "$ROOT/scripts/lean-case-count.py"
expect "Lean accepts the CI case count" 0 env REQUESTED_CASES=20000 python3 "$ROOT/scripts/lean-case-count.py"
has "Lean passes the requested count to proptest" "$WORK/out" "PROPTEST_CASES=20000"

# before <file> <first> <second>: both lines are there, the first earlier.
before() {
  awk -v a="$2" -v b="$3" '$0 == a && !x { x = NR } $0 == b && !y { y = NR } END { exit !(x && y && x < y) }' "$1"
}

# The tree of the time limits' cases: a package with integration targets, one
# of them a directory, and unit tests in nested modules, one by `#[path]`.
: > "$TIME_LIMITS_CHANGED"
mkdir -p "$TIME_LIMITS_SOURCES/crates/kernel/tests/dir_test" "$TIME_LIMITS_SOURCES/crates/kernel/src/unit" "$TIME_LIMITS_SOURCES/crates/kernel/src/bin"
printf '[package]\nname = "trovato-kernel"\n\n[dependencies]\nname = "other"\n' > "$TIME_LIMITS_SOURCES/crates/kernel/Cargo.toml"
for t in a b big slow queue small many zero_downtime field_index new w1; do : > "$TIME_LIMITS_SOURCES/crates/kernel/tests/${t}_test.rs"; done
: > "$TIME_LIMITS_SOURCES/crates/kernel/tests/dir_test/main.rs"
for f in lib unit unit/deep main; do : > "$TIME_LIMITS_SOURCES/crates/kernel/src/$f.rs"; done
printf '#[path = "%s.rs"]\nmod %s;\n' deep_cases cases deep_more more > "$TIME_LIMITS_SOURCES/crates/kernel/src/unit/deep.rs"
for f in deep_cases deep_more; do : > "$TIME_LIMITS_SOURCES/crates/kernel/src/unit/$f.rs"; done
# changing <file>... -- <command...>: runs it as in a change to those files.
changing() {
  : > "$WORK/changed"
  while [ "$1" != -- ]; do echo "$1" >> "$WORK/changed"; shift; done
  shift
  TIME_LIMITS_CHANGED="$WORK/changed" "$@"
}
KT=crates/kernel/tests

timings() { # timings <MINE> <input>, writing $WORK/targets and $WORK/tests
  rm -f "$WORK/targets" "$WORK/tests"
  MINE="$1" awk -v targets="$WORK/targets" -v tests="$WORK/tests" \
    -f "$ROOT/scripts/ci-test-timings.awk" < "$2" > /dev/null
}

# No groups but the ones a case makes (.config/ci-test-groups.txt): the made up
# workspaces have none of its targets.
export TEST_GROUPS=/dev/null

budget_cases() {
# ── ci-test-timings.awk ──────────────────────────────────────────────────────

cat > "$WORK/cargo.out" <<'EOF'
     Running tests/front_page_test.rs (target/debug/deps/front_page_test-0123abcd)

running 2 tests
test a_fast_one ... ok <0.012s>
test the_page_lists_items ... ok <1.250s>

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.26s

     Running elsewhere/custom.rs (target/debug/deps/custom_path-89ef0123)

running 1 test
test with spaces in its output ... ok <35.000s>

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 35.00s
EOF
MINE="trovato-kernel front_page_test
trovato-kernel custom-path"
expect "timings: a run of listed targets passes" 0 timings "$MINE" "$WORK/cargo.out"
has "timings: a target's time" "$WORK/targets" "trovato-kernel::front_page_test 1.26"
has "timings: each test's own time" "$WORK/tests" "trovato-kernel::front_page_test the_page_lists_items 1.250"
has "timings: a target outside tests/ is recorded under its own name" "$WORK/targets" "trovato-kernel::custom-path 35.00"
has "timings: a test is recorded with its target" "$WORK/tests" "trovato-kernel::custom-path with spaces in its output 35.000"

expect "timings: a listed target that never reports fails" 1 timings "$MINE
trovato-kernel never_ran_test" "$WORK/cargo.out"
expect "timings: a binary that is not on the list fails" 1 timings "trovato-kernel front_page_test" "$WORK/cargo.out"

# What CI sees: CARGO_TERM_COLOR=always colours cargo's own lines.
E=$(printf '\033')
sed "s/^     Running /${E}[1m${E}[92m     Running${E}[0m /" "$WORK/cargo.out" > "$WORK/colour.out"
expect "timings: coloured cargo output" 0 timings "$MINE" "$WORK/colour.out"
has "timings: a target's time, coloured" "$WORK/targets" "trovato-kernel::front_page_test 1.26"

cat > "$WORK/doc.out" <<'EOF'
   Doc-tests trovato_kernel

running 1 test
test crates/kernel/src/lib.rs - f (line 1) ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 35.20s
EOF
sed "s/^   Doc-tests /${E}[1m${E}[92m   Doc-tests${E}[0m /" "$WORK/doc.out" > "$WORK/doc-colour.out" && mv "$WORK/doc-colour.out" "$WORK/doc.out"
rm -f "$WORK/doc.txt"
expect "timings: doc tests" 0 sh -c "awk -v doc=1 -v targets='$WORK/doc.txt' -f '$ROOT/scripts/ci-test-timings.awk' < '$WORK/doc.out'"
has "timings: a crate's doc tests are one entry" "$WORK/doc.txt" "doc::trovato_kernel 35.20"

# ── ci-slow-tests.sh ─────────────────────────────────────────────────────────

budget() { ALLOW="$WORK/allow.txt" "$ROOT/scripts/ci-slow-tests.sh" "$@"; }

cat > "$WORK/allow.txt" <<'EOF'
trovato-kernel::queue_test | 32 | its tests queue on one lock by design
trovato-kernel::slow_test one_slow_test | 20 | measured
EOF

# Eight 16 s tests, four at a time, make a target of 32 s: no test is slow.
: > "$WORK/many.tests"
for i in 1 2 3 4 5 6 7 8; do echo "trovato-kernel::many_test test_$i 16.0" >> "$WORK/many.tests"; done
expect "budget: many tests inside 30 s each pass, whatever their target's total" 0 budget "$WORK/many.tests"

echo "trovato-kernel::zero_downtime_test a_new_slow_one 35.0" > "$WORK/slow.tests"
out_has() { # out_has <name> <text>: the last run's output contains the text
  if grep -qF -- "$2" "$WORK/out"; then pass "$1"; else fail "$1"; echo "     wanted: $2"; sed 's/^/     got:    /' "$WORK/out"; fi
}
quiet() { # quiet <name>: the last run said nothing was over
  if grep -Eq '::(error|warning)::' "$WORK/out"; then fail "$1"; sed 's/^/     got:    /' "$WORK/out"; else pass "$1"; fi
}
one_test() { echo "trovato-kernel::zero_downtime_test a_new_slow_one $1" > "$WORK/slow.tests"; }
one_test 30.0
expect "budget: a test of 30 s passes" 0 budget "$WORK/slow.tests"
quiet "budget: and nothing is said of it"
one_test 30.1
: > "$WORK/summary.md"
expect "budget: a test of 30.1 s that nobody changed passes" 0 env GITHUB_STEP_SUMMARY="$WORK/summary.md" ALLOW="$WORK/allow.txt" "$ROOT/scripts/ci-slow-tests.sh" "$WORK/slow.tests"
out_has "budget: with a warning that names it, its time and its limit" "::warning::trovato-kernel::zero_downtime_test a_new_slow_one took 30.1 s, over the 30 s budget"
has "budget: and a line in the job summary" "$WORK/summary.md" "- trovato-kernel::zero_downtime_test a_new_slow_one took 30.1 s, over the 30 s budget, and is not in .config/slow-tests.txt. Not changed here, so it blocks only over 60 s."
one_test 60.0
expect "budget: a test of 60 s nobody changed still passes" 0 budget "$WORK/slow.tests"
one_test 60.1
expect "budget: a test of 60.1 s fails, whoever changed it" 1 budget "$WORK/slow.tests"
out_has "budget: the failure names the test" "::error::trovato-kernel::zero_downtime_test a_new_slow_one took 60.1 s"
one_test 30.1
expect "budget: a test of 30.1 s in a file changed here passes" 0 changing $KT/zero_downtime_test.rs -- budget "$WORK/slow.tests"
out_has "budget: with a warning that a follow-up is owed" "a follow-up pull request is owed to make it faster"
one_test 33.0
expect "budget: exactly a tenth over in a file changed here passes" 0 changing $KT/zero_downtime_test.rs -- budget "$WORK/slow.tests"
one_test 33.1
expect "budget: just above a tenth over in a file changed here fails" 1 changing $KT/zero_downtime_test.rs -- budget "$WORK/slow.tests"
out_has "budget: and says the file was changed here" "its file was changed here"
expect "budget: the same in another file's change passes" 0 changing $KT/a_test.rs crates/kernel/src/lib.rs -- budget "$WORK/slow.tests"
expect "budget: with no list of changed files the test counts as changed" 1 env TIME_LIMITS_CHANGED="$WORK/no-such-list" ALLOW="$WORK/allow.txt" "$ROOT/scripts/ci-slow-tests.sh" "$WORK/slow.tests"
out_has "budget: and says why" "cannot be read, so every test counts as changed here"
echo "trovato-kernel::no_such_test slow 33.1" > "$WORK/nofile.tests"
expect "budget: a test whose file is not found counts as changed" 1 budget "$WORK/nofile.tests"
echo "trovato-kernel::dir_test slow 33.1" > "$WORK/dir.tests"
expect "budget: a target that is a directory is changed by any file in it" 1 changing $KT/dir_test/part.rs -- budget "$WORK/dir.tests"
expect "budget: and by no other" 0 changing $KT/dir_test_other.rs -- budget "$WORK/dir.tests"
grep -v '^own_tolerance ' "$ROOT/.config/ci-budgets.txt" > "$WORK/no-tolerance.txt"
expect "budget: a budgets file without own_tolerance fails" 1 env BUDGETS="$WORK/no-tolerance.txt" "$ROOT/scripts/ci-slow-tests.sh" "$WORK/many.tests"

echo "trovato-kernel::slow_test one_slow_test 35.0" > "$WORK/allowed.tests"
expect "budget: an allowlisted test inside twice its time passes" 0 budget "$WORK/allowed.tests"
echo "trovato-kernel::slow_test one_slow_test 40.1" > "$WORK/allowed.tests"
expect "budget: just over twice its time it warns" 0 budget "$WORK/allowed.tests"
out_has "budget: and names the line" "::warning::trovato-kernel::slow_test one_slow_test took 40.1 s, over twice the 20.0 s"
expect "budget: and in a change to its file up to a tenth over" 0 changing $KT/slow_test.rs -- budget "$WORK/allowed.tests"
echo "trovato-kernel::slow_test one_slow_test 44.1" > "$WORK/allowed.tests"
expect "budget: where it then fails" 1 changing $KT/slow_test.rs -- budget "$WORK/allowed.tests"
echo "trovato-kernel::slow_test one_slow_test 80.1" > "$WORK/allowed.tests"
expect "budget: over twice that line it fails, whoever changed it" 1 budget "$WORK/allowed.tests"
echo "trovato-kernel::slow_test another_test 61.0" > "$WORK/neighbour.tests"
expect "budget: allowing one test does not allow its neighbour" 1 budget "$WORK/neighbour.tests"

echo "trovato-kernel::queue_test waited_for_the_lock 40.0" > "$WORK/queue.tests"
expect "budget: a target entry covers its tests" 0 budget "$WORK/queue.tests"
echo "trovato-kernel::queue_test waited_for_ever 128.5" > "$WORK/queue2.tests"
expect "budget: a target entry still fails, at twice the line of twice its time" 1 budget "$WORK/queue2.tests"

expect "budget: a 35 s crate of doc tests nobody changed warns" 0 budget "$WORK/doc.txt"
out_has "budget: by name" "::warning::doc::trovato_kernel took 35.2 s"
expect "budget: and fails in a change to that crate's source" 1 changing crates/kernel/src/unit.rs -- budget "$WORK/doc.txt"
expect "budget: but not in one to its tests" 0 changing $KT/a_test.rs -- budget "$WORK/doc.txt"
echo "doc::trovato_kernel 60.1" > "$WORK/doc60.txt"
expect "budget: and over 60 s whoever changed it" 1 budget "$WORK/doc60.txt"

expect "budget: a missing report fails" 1 budget "$WORK/many.tests" "$WORK/no-such-junit.xml"
: > "$WORK/empty.xml"
expect "budget: an empty report fails" 1 budget "$WORK/many.tests" "$WORK/empty.xml"

junit() { # junit <binary id> <test name> <seconds>
  printf '<testsuites><testsuite name="x"><testcase classname="%s" name="%s" time="%s"/></testsuite></testsuites>\n' "$1" "$2" "$3" > "$WORK/junit.xml"
}
junit trovato-kernel unit::slow 33.1
expect "budget: a unit test of 33.1 s nobody changed warns" 0 budget "$WORK/junit.xml"
out_has "budget: by its name" "::warning::trovato-kernel unit::slow took 33.1 s"
expect "budget: and fails in a change to its module's file" 1 changing crates/kernel/src/unit.rs -- budget "$WORK/junit.xml"
expect "budget: but not in one to another module's" 0 changing crates/kernel/src/unit/deep.rs crates/kernel/src/lib.rs -- budget "$WORK/junit.xml"
junit trovato-kernel unit::deep::tests::slow 33.1
expect "budget: a unit test in an inline module is its file's" 1 changing crates/kernel/src/unit/deep.rs -- budget "$WORK/junit.xml"
expect "budget: and not its parent's" 0 changing crates/kernel/src/unit.rs -- budget "$WORK/junit.xml"
expect "budget: nor a file's that names another module by #[path]" 0 changing crates/kernel/src/unit/deep_cases.rs -- budget "$WORK/junit.xml"
junit trovato-kernel unit::deep::cases::slow 33.1
expect "budget: a unit test in a file its module names by #[path] is that file's" 1 changing crates/kernel/src/unit/deep_cases.rs -- budget "$WORK/junit.xml"
expect "budget: and not its sibling's or the naming file's" 0 changing crates/kernel/src/unit/deep_more.rs crates/kernel/src/unit/deep.rs -- budget "$WORK/junit.xml"
junit trovato-kernel::bin/trovato tests::slow 33.1
expect "budget: a binary's unit test is its main.rs's" 1 changing crates/kernel/src/main.rs -- budget "$WORK/junit.xml"
expect "budget: and not the library's" 0 changing crates/kernel/src/lib.rs -- budget "$WORK/junit.xml"
junit trovato-kernel::a_test tests::slow 33.1
expect "budget: an integration target nextest ran (the Cluster job's) is its file's" 1 changing $KT/a_test.rs -- budget "$WORK/junit.xml"
junit trovato-kernel unit::slow 60.1
expect "budget: a unit test of 60.1 s fails, whoever changed it" 1 budget "$WORK/junit.xml"
echo "<testsuites" > "$WORK/broken.xml"
expect "budget: a report that is not XML fails" 1 budget "$WORK/broken.xml"

# ── ci-test-shard.sh ─────────────────────────────────────────────────────────

# A cargo that only answers `metadata`, for the checks the script makes before
# it builds anything.
mkdir -p "$WORK/bin"
cat > "$WORK/bin/cargo" <<'EOF'
#!/bin/sh
[ "$1" = metadata ] || { echo "fake cargo: $*" >&2; exit 99; }
cat "$FAKE_METADATA"
EOF
chmod +x "$WORK/bin/cargo"
cat > "$WORK/dupes.json" <<'EOF'
{"packages": [
  {"name": "a", "targets": [{"name": "shared_test", "kind": ["test"]}, {"name": "only_a_test", "kind": ["test"]}]},
  {"name": "b", "targets": [{"name": "shared_test", "kind": ["test"]}]}
]}
EOF
shard() { PATH="$WORK/bin:$PATH" FAKE_METADATA="$1" SHARD=1 TOTAL_SHARDS=3 "$ROOT/scripts/ci-test-shard.sh"; }
expect "shard: a target name in two packages is refused" 1 shard "$WORK/dupes.json"
if grep -q "shared_test" "$WORK/out" && ! grep -q "fake cargo" "$WORK/out"; then
  pass "shard: it is refused by name, before anything runs"
else
  fail "shard: it is refused by name, before anything runs"; sed 's/^/     /' "$WORK/out"
fi

expect "budget: an @target line is the target budget's, not a malformed test entry" 0 env ALLOW="$ROOT/.config/slow-tests.txt" "$ROOT/scripts/ci-slow-tests.sh" "$WORK/many.tests"
echo "trovato-kernel::field_index_test some_test 61.0" > "$WORK/target-line.tests"
expect "budget: an @target line exempts no test from the 30 s budget" 1 env ALLOW="$ROOT/.config/slow-tests.txt" "$ROOT/scripts/ci-slow-tests.sh" "$WORK/target-line.tests"

rm -f "$WORK/pass.time"
expect "shard: a pass that stops early still fails" 1 env PASS_TIME_FILE="$WORK/pass.time" PATH="$WORK/bin:$PATH" FAKE_METADATA="$WORK/dupes.json" SHARD=1 TOTAL_SHARDS=3 "$ROOT/scripts/ci-test-shard.sh"
if grep -qE '^[0-9]+$' "$WORK/pass.time" 2> /dev/null; then pass "shard: PASS_TIME_FILE holds the pass's seconds however it ends"; else fail "shard: PASS_TIME_FILE holds the pass's seconds however it ends"; fi

# The bundle: a cargo and a bundle binary that only pretend, for what the
# script selects, generates and runs. The cargo answers `metadata` with
# FAKE_METADATA, `test --no-run` with the bundle as the one artifact, and
# `test` (the targets outside the bundle) with one passing test each; every
# call is logged. The bundle lists FAKE_LIST (or fails if FAKE_LIST_FAIL is
# set) and runs the names it is given, failing FAKE_FAIL, dying at FAKE_ABORT
# and leaving FAKE_SKIP out without a word. FAKE_EXTRA is a test it was not given.
mkdir -p "$WORK/bb" "$WORK/bk/tests"
cat > "$WORK/bb/cargo" <<'EOF'
#!/bin/sh
echo "cargo $*" >> "$WORK_LOG"
case "$1 $2" in
  "metadata "*) cat "$FAKE_METADATA" ;;
  "test --no-run")
    prev=""
    for a in "$@"; do
      if [ "$prev" = --test ]; then
        case "$a" in
          # With FAKE_PARTS set, each part of a split bundle is its own
          # binary (bundle.part<k>), so a target run from the wrong part shows.
          ci_shard_bundle_all_[0-9]*) exe=$FAKE_BUNDLE; [ -z "${FAKE_PARTS:-}" ] || exe="$FAKE_BUNDLE.part${a##*_}"
            echo "{\"reason\":\"compiler-artifact\",\"target\":{\"name\":\"$a\",\"kind\":[\"test\"]},\"executable\":\"$exe\"}" ;;
          ci_shard_bundle_*) echo "{\"reason\":\"compiler-artifact\",\"target\":{\"name\":\"$a\",\"kind\":[\"test\"]},\"executable\":\"$FAKE_BUNDLE\"}" ;;
          *) echo "{\"reason\":\"compiler-artifact\",\"target\":{\"name\":\"$a\",\"kind\":[\"test\"]},\"executable\":\"${FAKE_REST:-/nowhere}/$(echo "$a" | tr - _)-0123abcd\",\"manifest_path\":\"${FAKE_PKG:-/nowhere}/Cargo.toml\"}" ;;
        esac
      fi
      prev=$a
    done
    echo "{\"reason\":\"compiler-artifact\",\"target\":{\"name\":\"trovato\",\"kind\":[\"bin\"]},\"executable\":\"/fake/target/debug/trovato\"}" ;;
  "test --no-fail-fast")
    prev=""
    for a in "$@"; do
      if [ "$prev" = --test ]; then
        printf '     Running tests/%s.rs (target/debug/deps/%s-0123abcd)\n\nrunning 1 test\ntest only ... ok <0.010s>\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\n' "$a" "$(echo "$a" | tr - _)"
      fi
      prev=$a
    done ;;
  *) echo "fake cargo: $*" >&2; exit 99 ;;
esac
EOF
cat > "$WORK/bb/rustc" <<'EOF'
#!/bin/sh
echo "host: x86_64-unknown-linux-gnu"
EOF
cat > "$WORK/bb/bundle" <<'EOF'
#!/bin/sh
# Called by another name (a part, bundle.part<k>), it lists FAKE_LIST.<name>
# when there is one and logs under that name.
me=$(basename "$0")
if [ "$1" = --list ]; then
  [ -z "${FAKE_LIST_FAIL:-}" ] || exit 101
  if [ -r "$FAKE_LIST.$me" ]; then cat "$FAKE_LIST.$me"; else cat "$FAKE_LIST"; fi; exit 0
fi
echo "$me $*" >> "$WORK_LOG"
shift # --exact
n=0; for a in "$@"; do case "$a" in -Z) break ;; esac; n=$((n + 1)); done
printf '\nrunning %d tests\n' "$n"
bad=0
for a in "$@"; do
  case "$a" in -Z) break ;; esac
  if [ "$a" = "${FAKE_ABORT:-}" ]; then echo "thread '$a' has overflowed its stack" >&2; exit 134; fi
  if [ "$a" = "${FAKE_SKIP:-}" ]; then continue; fi
  if [ "$a" = "${FAKE_FAIL:-}" ]; then echo "test $a ... FAILED <0.010s>"; bad=1; else echo "test $a ... ok <0.010s>"; fi
done
if [ -n "${FAKE_EXTRA:-}" ]; then echo "test $FAKE_EXTRA ... ok <0.010s>"; fi
if [ "$bad" = 1 ]; then printf '\nfailures:\n\n---- %s stdout ----\nthread %s panicked at x.rs:1:1:\nit broke\n\n\nfailures:\n    %s\n' "$FAKE_FAIL" "$FAKE_FAIL" "$FAKE_FAIL"; fi
if [ "$bad" = 1 ]; then r=FAILED; else r=ok; fi
printf '\ntest result: %s. %d passed; %d failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s\n\n' "$r" "$((n - bad))" "$bad"
exit "$bad"
EOF
chmod +x "$WORK/bb/cargo" "$WORK/bb/rustc" "$WORK/bb/bundle"
K="$WORK/bk"
cat > "$WORK/bundle.json" <<EOF
{"packages": [
  {"name": "trovato-kernel", "targets": [
    {"name": "a_test", "kind": ["test"], "src_path": "$K/tests/a_test.rs"},
    {"name": "b_test", "kind": ["test"], "src_path": "$K/tests/b_test.rs"},
    {"name": "dir_test", "kind": ["test"], "src_path": "$K/tests/dir_test/main.rs"},
    {"name": "dashed-test", "kind": ["test"], "src_path": "$K/tests/dashed-test.rs"},
    {"name": "ci_shard_bundle_2", "kind": ["test"], "src_path": "$K/tests/ci_shard_bundle_2.rs"},
    {"name": "trovato_kernel", "kind": ["lib"], "src_path": "$K/src/lib.rs"}]},
  {"name": "trovato-mcp", "targets": [{"name": "mcp_test", "kind": ["test"], "src_path": "/elsewhere/tests/mcp_test.rs"}]}
]}
EOF
printf 'a_test::one: test\na_test::two: test\ndir_test::inner: test\n' > "$WORK/bundle.list"
bshard() {
  rm -f "$WORK/bundle.log"
  env PATH="$WORK/bb:$PATH" TEST_GROUPS="${GROUPED:-/dev/null}" WORK_LOG="$WORK/bundle.log" FAKE_METADATA="${META:-$WORK/bundle.json}" FAKE_LIST="${LIST:-$WORK/bundle.list}" \
    FAKE_BUNDLE="$WORK/bb/bundle" KERNEL_DIR="$K" CARGO_TARGET_DIR="$WORK/btarget" WEIGHTS="$WORK/bweights.txt" \
    SHARD=1 TOTAL_SHARDS=1 "$@" "$ROOT/scripts/ci-test-shard.sh"
}
echo "@default 17" > "$WORK/bweights.txt"
expect "partition: five unlisted targets" 0 bshard
cp "$WORK/out" "$WORK/out.copy"
expect "partition: each gets @default" 0 grep -F "planned load, shard 1: 85 s" "$WORK/out.copy"
echo "@default 10" > "$WORK/bweights.txt"
logs() { # logs <name> <text>: the fake cargo and bundle were called with the text
  if grep -qF -- "$2" "$WORK/bundle.log" 2> /dev/null; then pass "$1"; else fail "$1"; echo "     wanted: $2"; sed 's/^/     log:    /' "$WORK/bundle.log" 2> /dev/null; fi
}
expect "bundle: a shard of bundled and unbundled targets passes" 0 bshard
B="$WORK/btarget/ci-bundle/1/ci_shard_bundle_1.rs"
if grep -qF "#[path = \"$K/tests/dir_test/main.rs\"]" "$B" && grep -qx 'mod dir_test;' "$B"; then pass "bundle: a target is included by the source path cargo gives"; else fail "bundle: a target is included by the source path cargo gives"; cat "$B"; fi
if grep -q 'dashed' "$B"; then fail "bundle: a target name that is no identifier is left out of it"; else pass "bundle: a target name that is no identifier is left out of it"; fi
logs "bundle: and runs from its own binary" "--test dashed-test"
logs "bundle: another package's target runs from its own" "--test mcp_test"
logs "bundle: the build names this shard's bundle" "--test ci_shard_bundle_1"
logs "bundle: a target runs exactly its own tests" "bundle --exact a_test::one a_test::two -Z"
if grep -q 'b_test' "$WORK/bundle.log"; then fail "bundle: a target with no tests starts no process"; else pass "bundle: a target with no tests starts no process"; fi
if grep -q 'ci_shard_bundle_2' "$WORK/out"; then fail "bundle: another shard's bundle file is not a target"; else pass "bundle: another shard's bundle file is not a target"; fi
if [ -e "$K/tests/ci_shard_bundle_1.rs" ]; then fail "bundle: the generated file is removed on exit"; else pass "bundle: the generated file is removed on exit"; fi
expect "bundle: a failing test fails the shard" 1 bshard FAKE_FAIL=a_test::one
logs "bundle: and the targets after it still run" "bundle --exact dir_test::inner -Z"
expect "bundle: a listing that fails fails the shard" 1 bshard FAKE_LIST_FAIL=1
: > "$WORK/empty.list"
LIST="$WORK/empty.list" expect "bundle: a listing of no tests fails the shard" 1 bshard
sed 's/"name": "mcp_test"/"name": "ci_shard_bundle"/' "$WORK/bundle.json" > "$WORK/reserved.json"
META="$WORK/reserved.json" expect "bundle: another package's target named ci_shard_bundle is refused" 1 bshard
if grep -qF "trovato-mcp ci_shard_bundle" "$WORK/out" && ! grep -q "cargo test" "$WORK/bundle.log"; then pass "bundle: by name, before anything builds"; else fail "bundle: by name, before anything builds"; sed 's/^/     /' "$WORK/out"; fi
# PREBUILD and PREBUILT (B219): one build of every target, then shards that
# run from it and build nothing. A stand-in for a target outside the bundle
# (FAKE_REST-<target>) passes one test and logs where it ran.
mkdir -p "$WORK/pkg" "$WORK/rest"
for t in mcp_test dashed_test; do
  cat > "$WORK/rest/$t-0123abcd" <<'EOF'
#!/bin/sh
echo "rest $(basename "$0") in $(pwd) manifest $CARGO_MANIFEST_DIR bootstrap $RUSTC_BOOTSTRAP args $*" >> "$WORK_LOG"
printf '\nrunning 1 test\ntest only ... ok <0.010s>\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\n'
EOF
  chmod +x "$WORK/rest/$t-0123abcd"
done
pshard() { bshard FAKE_REST="$WORK/rest" FAKE_PKG="$WORK/pkg" "$@"; }
M="$WORK/prebuilt/manifest.txt"
mkdir -p "$WORK/prebuilt"
expect "prebuild: every target builds, and nothing runs" 0 pshard PREBUILD="$M" SHARD= TOTAL_SHARDS=
logs "prebuild: one bundle of every shard's kernel targets" "--test ci_shard_bundle_all"
logs "prebuild: with cargo's timing report, for ci-slow-build.sh" "--timings"
logs "prebuild: and the other targets in the same cargo invocation" "--test dashed-test --test mcp_test --test ci_shard_bundle_all"
if grep -qE "^bundle |cargo test --no-fail-fast" "$WORK/bundle.log"; then fail "prebuild: runs no test"; sed 's/^/     log:    /' "$WORK/bundle.log"; else pass "prebuild: runs no test"; fi
B="$WORK/btarget/ci-bundle/all/ci_shard_bundle_all.rs"
if grep -qx 'mod a_test;' "$B" && grep -qx 'mod b_test;' "$B" && grep -qx 'mod dir_test;' "$B"; then pass "prebuild: the bundle holds every bundleable kernel target"; else fail "prebuild: the bundle holds every bundleable kernel target"; cat "$B"; fi
has "prebuild: the manifest names the bundle" "$M" "bundle $WORK/bb/bundle"
has "prebuild: a target outside the bundle, with its package directory" "$M" "test trovato-mcp mcp_test $WORK/rest/mcp_test-0123abcd $WORK/pkg"
has "prebuild: a kernel target the bundle cannot hold" "$M" "test trovato-kernel dashed-test $WORK/rest/dashed_test-0123abcd $WORK/pkg"
has "prebuild: the binaries the tests start" "$M" "bin /fake/target/debug/trovato"
if [ -e "$K/tests/ci_shard_bundle_all.rs" ]; then fail "prebuild: the generated file is removed on exit"; else pass "prebuild: the generated file is removed on exit"; fi
expect "prebuilt: a shard runs from the manifest" 0 pshard PREBUILT="$M" TIMINGS_FILE="$WORK/pre.txt"
if grep -q "^cargo test" "$WORK/bundle.log"; then fail "prebuilt: and builds nothing"; sed 's/^/     log:    /' "$WORK/bundle.log"; else pass "prebuilt: and builds nothing"; fi
logs "prebuilt: a bundled target runs exactly its own tests" "bundle --exact a_test::one a_test::two -Z"
logs "prebuilt: another target runs from its binary, in its package, as cargo runs it" "rest mcp_test-0123abcd in $WORK/pkg manifest $WORK/pkg bootstrap 1 args -Z unstable-options --report-time"
if grep -q "^trovato-mcp::mcp_test " "$WORK/pre.txt" && grep -q "^trovato-kernel::dashed-test " "$WORK/pre.txt" && grep -q "^trovato-kernel::a_test " "$WORK/pre.txt"; then pass "prebuilt: every target is timed under its own name"; else fail "prebuilt: every target is timed under its own name"; cat "$WORK/pre.txt"; fi
grep -v ' mcp_test ' "$M" > "$WORK/prebuilt/short.txt"
expect "prebuilt: a target the manifest does not name fails the shard" 1 pshard PREBUILT="$WORK/prebuilt/short.txt"
logs "prebuilt: and the targets after it still run" "bundle --exact dir_test::inner -Z"
grep -v '^module dir_test ' "$M" > "$WORK/prebuilt/nomodule.txt"
expect "prebuilt: a bundled target the manifest does not hold fails the shard" 1 pshard PREBUILT="$WORK/prebuilt/nomodule.txt"
has "prebuild: the manifest says which bundle holds a kernel target" "$M" "module a_test $WORK/bb/bundle"
# BUNDLE_PARTS: the kernel targets split over several bundles, round robin.
M2="$WORK/prebuilt/parts.txt"
expect "prebuild: BUNDLE_PARTS splits the bundle" 0 pshard PREBUILD="$M2" BUNDLE_PARTS=2 SHARD= TOTAL_SHARDS=
logs "prebuild: every part in the one cargo invocation" "--test ci_shard_bundle_all_1 --test ci_shard_bundle_all_2"
P1="$WORK/btarget/ci-bundle/all/ci_shard_bundle_all_1.rs"
P2="$WORK/btarget/ci-bundle/all/ci_shard_bundle_all_2.rs"
if grep -qx 'mod a_test;' "$P1" && grep -qx 'mod b_test;' "$P2" && grep -qx 'mod dir_test;' "$P1" && ! grep -q 'mod a_test;' "$P2"; then
  pass "prebuild: each target in exactly one part"
else
  fail "prebuild: each target in exactly one part"; cat "$P1" "$P2"
fi
if [ "$(grep -c '^module ' "$M2")" = 3 ] && [ "$(grep -c '^bundle ' "$M2")" = 2 ]; then pass "prebuild: the manifest names both parts and every target"; else fail "prebuild: the manifest names both parts and every target"; cat "$M2"; fi
if ls "$K"/tests/ci_shard_bundle_all* > /dev/null 2>&1; then fail "prebuild: every generated part is removed on exit"; else pass "prebuild: every generated part is removed on exit"; fi
expect "prebuilt: a shard runs from the parts" 0 pshard PREBUILT="$M2"
logs "prebuilt: a target of the first part runs exactly its own tests" "bundle --exact dir_test::inner -Z"
# Each part its own binary with its own tests: a target must run from the
# part that holds it (b_test is the second part's; the first lists none of
# it, so running it from there runs nothing).
ln -sf bundle "$WORK/bb/bundle.part1"; ln -sf bundle "$WORK/bb/bundle.part2"
printf 'a_test::one: test\na_test::two: test\ndir_test::inner: test\n' > "$WORK/bundle.list.bundle.part1"
printf 'b_test::solo: test\n' > "$WORK/bundle.list.bundle.part2"
M3="$WORK/prebuilt/parts3.txt"
expect "prebuild: each part its own binary" 0 pshard FAKE_PARTS=1 PREBUILD="$M3" BUNDLE_PARTS=2 SHARD= TOTAL_SHARDS=
expect "prebuilt: a shard runs from parts that are separate binaries" 0 pshard FAKE_PARTS=1 PREBUILT="$M3"
logs "prebuilt: a target of the first part runs from the first part" "bundle.part1 --exact a_test::one a_test::two -Z"
logs "prebuilt: a target of the second part runs from the second part" "bundle.part2 --exact b_test::solo -Z"
if grep -q "bundle.part1 --exact b_test" "$WORK/bundle.log"; then fail "prebuilt: and not from the first"; else pass "prebuilt: and not from the first"; fi
expect "prebuild: BUNDLE_PARTS without PREBUILD is refused" 1 bshard BUNDLE_PARTS=2
expect "prebuilt: a missing manifest fails" 1 pshard PREBUILT="$WORK/prebuilt/none.txt"
expect "prebuilt: PREBUILD and PREBUILT at once fail" 1 pshard PREBUILD="$M.2" PREBUILT="$M"
expect "prebuilt: BUNDLE=0 is refused" 1 pshard PREBUILT="$M" BUNDLE=0
# GROUPS (B575ci, .config/ci-test-groups.txt): the targets of a group run in one
# process, and each is still reported as its own.
cat > "$WORK/groups.txt" <<'EOF'
# made up
trovato-kernel::a_test small
trovato-kernel::b_test small
EOF
printf 'a_test::one: test\na_test::two: test\nb_test::solo: test\ndir_test::inner: test\n' > "$WORK/group.list"
gshard() { GROUPED="${GROUPED:-$WORK/groups.txt}" LIST="$WORK/group.list" bshard "$@"; }
nolog() { # nolog <name> <text>: nothing was called with the text
  if grep -qF -- "$2" "$WORK/bundle.log"; then fail "$1"; sed 's/^/     log:    /' "$WORK/bundle.log"; else pass "$1"; fi
}
says() { # says <name> <text>: the shard's output (kept in group.out) has it
  if grep -qF -- "$2" "$WORK/group.out"; then pass "$1"; else fail "$1"; echo "     wanted: $2"; sed 's/^/     got:    /' "$WORK/group.out"; fi
}
rm -f "$WORK/g.txt" "$WORK/g.tests"
expect "group: a shard with a group passes" 0 gshard TIMINGS_FILE="$WORK/g.txt" TEST_TIMINGS_FILE="$WORK/g.tests"
cp "$WORK/out" "$WORK/group.out"
logs "group: its targets run in one process" "bundle --exact a_test::one a_test::two b_test::solo -Z"
nolog "group: and in no other" "bundle --exact a_test::one a_test::two -Z"
logs "group: a target outside it runs alone" "bundle --exact dir_test::inner -Z"
has "group: each test is recorded under its own target and name" "$WORK/g.tests" "trovato-kernel::b_test solo 0.010"
has "group: a target is announced as when it runs alone" "$WORK/group.out" "     Running tests/b_test.rs (ci_shard_bundle::b_test)"
has "group: and its tests are named as when it runs alone" "$WORK/group.out" "test two ... ok <0.010s>"
if [ "$(grep -c 'test two \.\.\.' "$WORK/group.out")" = 1 ]; then pass "group: once"; else fail "group: once"; cat "$WORK/group.out"; fi
# The process says 0.02 s; a_test had two of its three equal tests.
if awk '$1 ~ /::a_test$/ { a = $2 } $1 ~ /::b_test$/ { b = $2 } END { exit !(a > b && b > 0 && a + b > 0.019 && a + b < 0.021) }' "$WORK/g.txt"; then pass "group: the times of its targets add up to the process's, by their tests' own"; else fail "group: the times of its targets add up to the process's, by their tests' own"; cat "$WORK/g.txt"; fi

expect "group: a failing member fails the shard" 1 gshard FAKE_FAIL=b_test::solo
cp "$WORK/out" "$WORK/group.out"
has "group: the failed test is named under its target" "$WORK/group.out" "test solo ... FAILED <0.010s>"
says "group: with what it printed" "it broke"
if awk '/^ *Running tests\/a_test/ { a = 1; next } /^ *Running / { a = 0 } a && /^test result: ok\. 2 passed; 0 failed/ { ok = 1 } END { exit !ok }' "$WORK/group.out"; then pass "group: and the other member passed"; else fail "group: and the other member passed"; cat "$WORK/group.out"; fi
logs "group: the targets after it still run" "bundle --exact dir_test::inner -Z"
expect "group: a process that dies partway fails the shard" 1 gshard FAKE_ABORT=a_test::two
cp "$WORK/out" "$WORK/group.out"
says "group: the test it died in is named" "a_test: two did not finish"
says "group: and those it never reached" "b_test: solo did not finish"
says "group: and what the process said last" "has overflowed its stack"
says "group: a member that did not finish has no time" "target trovato-kernel::b_test ran but reported no time"
logs "group: the targets after a dead one still run" "bundle --exact dir_test::inner -Z"
expect "group: a process that dies after a failure fails the shard" 1 gshard FAKE_FAIL=a_test::one FAKE_ABORT=a_test::two
cp "$WORK/out" "$WORK/group.out"
says "group: the failure is named" "test one ... FAILED <0.010s>"
says "group: and the test of the same target that never ended" "a_test: two did not finish"
expect "group: a test it was not given fails the shard, though the process passed" 1 gshard FAKE_EXTRA=dir_test::inner
if grep -qF "group small ran dir_test::inner, which it was not given" "$WORK/out"; then pass "group: and is named"; else fail "group: and is named"; cat "$WORK/out"; fi
expect "group: a test that did not run fails the shard, though the process passed" 1 gshard FAKE_SKIP=b_test::solo
cp "$WORK/out" "$WORK/group.out"
says "group: the count says so" "group small ran 2 of its 3 listed tests"
says "group: and names it" "b_test: solo did not finish"

expect "group: ONLY with one member passes" 0 gshard ONLY=b_test
logs "group: and runs that member alone" "bundle --exact b_test::solo -Z"
nolog "group: with none of the others" "a_test::one"
expect "group: GROUP_TARGETS=0 passes" 0 gshard GROUP_TARGETS=0
logs "group: and runs each member alone" "bundle --exact a_test::one a_test::two -Z"
nolog "group: with no group" "a_test::two b_test::solo"
expect "group: GROUP_TARGETS is 0 or 1" 1 gshard GROUP_TARGETS=no
echo "trovato-kernel::gone_test small" | cat "$WORK/groups.txt" - > "$WORK/groups-gone.txt"
GROUPED="$WORK/groups-gone.txt" expect "group: an entry that names no target fails" 1 gshard
if grep -qF "trovato-kernel::gone_test" "$WORK/out" && ! grep -q "cargo test" "$WORK/bundle.log"; then pass "group: by name, before anything builds"; else fail "group: by name, before anything builds"; cat "$WORK/out"; fi
echo "trovato-mcp::mcp_test small" | cat "$WORK/groups.txt" - > "$WORK/groups-out.txt"
GROUPED="$WORK/groups-out.txt" expect "group: a target no bundle can hold is refused" 1 gshard
echo "trovato-kernel::a_test other" | cat "$WORK/groups.txt" - > "$WORK/groups-twice.txt"
GROUPED="$WORK/groups-twice.txt" expect "group: a target in two groups is refused" 1 gshard
echo "trovato-kernel::dir_test" | cat "$WORK/groups.txt" - > "$WORK/groups-short.txt"
GROUPED="$WORK/groups-short.txt" expect "group: an entry with no group is refused" 1 gshard
GROUPED="$WORK/no-such-groups.txt" expect "group: a missing groups file fails" 1 gshard
# One bundle holds a group, whatever the number of bundles.
printf 'trovato-kernel::a_test small\ntrovato-kernel::dir_test small\n' > "$WORK/groups-apart.txt"
G="$WORK/prebuilt/group.txt"
GROUPED="$WORK/groups-apart.txt" expect "group: BUNDLE_PARTS splits round it" 0 gshard FAKE_REST="$WORK/rest" FAKE_PKG="$WORK/pkg" FAKE_PARTS=1 PREBUILD="$G" BUNDLE_PARTS=2 SHARD= TOTAL_SHARDS=
gpart() { awk -v t="$1" '$1 == "module" && $2 == t { print $3 }' "$G"; }
if [ "$(gpart a_test)" = "$(gpart dir_test)" ] && [ "$(gpart a_test)" != "$(gpart b_test)" ]; then pass "group: its targets are in one bundle, the other in the next"; else fail "group: its targets are in one bundle, the other in the next"; cat "$G"; fi
awk -v other="$(gpart b_test)" '$1 == "module" && $2 == "a_test" { $3 = other } { print }' "$G" > "$G.apart"
GROUPED="$WORK/groups-apart.txt" expect "group: a build that split it fails the shard" 1 gshard FAKE_REST="$WORK/rest" FAKE_PKG="$WORK/pkg" PREBUILT="$G.apart"
if grep -qF "group small is in more than one bundle" "$WORK/out"; then pass "group: and says why"; else fail "group: and says why"; cat "$WORK/out"; fi
# One shard holds a group, at the sum of its weights and one start.
cat > "$WORK/gweights.txt" <<'EOF'
@per_target 1
trovato-kernel::a_test 6
trovato-kernel::b_test 6
trovato-kernel::dir_test 9
trovato-kernel::dashed-test 1
trovato-mcp::mcp_test 1
EOF
expect "group: the partition is made" 0 gshard WEIGHTS="$WORK/gweights.txt" SHARD=1 TOTAL_SHARDS=2 PLAN_FILE="$WORK/gplan1.txt"
if grep -qF "planned load, shard 1: 13 s" "$WORK/out"; then pass "group: planned at its members' weights and one start"; else fail "group: planned at its members' weights and one start"; cat "$WORK/out"; fi
if [ "$(awk '{ printf "%s ", $2 }' "$WORK/gplan1.txt")" = "a_test b_test " ]; then pass "group: is one unit of the partition, on one shard"; else fail "group: is one unit of the partition, on one shard"; cat "$WORK/gplan1.txt"; fi
expect "group: every entry of .config/ci-test-groups.txt is a target that exists, in one group" 0 env -u TEST_GROUPS SHARD=1 TOTAL_SHARDS=6 PLAN_FILE="$WORK/real-plan.txt" "$ROOT/scripts/ci-test-shard.sh"
# PLAN_FILE (what scripts/test-all.sh asks the partition through): the lanes
# together hold every target exactly once, and nothing is built.
cat > "$WORK/plan.json" <<'EOF'
{"packages": [
  {"name": "a", "targets": [{"name": "t1_test", "kind": ["test"]}, {"name": "t2_test", "kind": ["test"]}, {"name": "cluster_test", "kind": ["test"]}]},
  {"name": "b", "targets": [{"name": "t3_test", "kind": ["test"]}, {"name": "lib_b", "kind": ["lib"]}]}
]}
EOF
for lane in 1 2; do
  PLAN_FILE="$WORK/plan$lane.txt" PATH="$WORK/bin:$PATH" FAKE_METADATA="$WORK/plan.json" SHARD=$lane TOTAL_SHARDS=2 "$ROOT/scripts/ci-test-shard.sh" > "$WORK/out" 2>&1 || true
done
if [ "$(cat "$WORK/plan1.txt" "$WORK/plan2.txt" | sort | tr '\n' ' ')" = "a t1_test a t2_test b t3_test " ]; then
  pass "shard: PLAN_FILE lanes hold every target once, and leave cluster_test out"
else
  fail "shard: PLAN_FILE lanes hold every target once, and leave cluster_test out"; cat "$WORK/plan1.txt" "$WORK/plan2.txt"
fi
# COVERAGE_OFFSETS=1 (the Coverage job, B219c): a shard with a
# `@coverage_shard` line gets fewer targets, every target still lands in
# exactly one shard, and without it (the Test job) the line changes nothing.
offsets() { # offsets <weights> <COVERAGE_OFFSETS>: "<shard 1's targets>|<shard 2's>"
  local lane
  for lane in 1 2; do
    WEIGHTS="$1" COVERAGE_OFFSETS="$2" PLAN_FILE="$WORK/offset$lane.txt" PATH="$WORK/bin:$PATH" FAKE_METADATA="$WORK/plan.json" \
      SHARD=$lane TOTAL_SHARDS=2 "$ROOT/scripts/ci-test-shard.sh" > "$WORK/out" 2>&1 || return 1
  done
  echo "$(awk '{ printf "%s ", $2 }' "$WORK/offset1.txt")|$(awk '{ printf "%s ", $2 }' "$WORK/offset2.txt")"
}
offsets_are() { # offsets_are <name> <weights> <COVERAGE_OFFSETS> <wanted>
  local got; got=$(offsets "$2" "$3" || echo failed)
  if [ "$got" = "$4" ]; then pass "$1"; else fail "$1"; echo "     wanted: $4"; echo "     got:    $got"; cat "$WORK/out"; fi
}
printf 'a::t1_test 30\na::t2_test 20\nb::t3_test 10\n' > "$WORK/offset-none.txt"
{ cat "$WORK/offset-none.txt"; echo "@coverage_shard1 25"; } > "$WORK/offset.txt"
offsets_are "offsets: the split without one" "$WORK/offset-none.txt" 1 "t1_test |t2_test t3_test "
offsets_are "offsets: the Test job's split ignores it" "$WORK/offset.txt" "" "t1_test |t2_test t3_test "
offsets_are "offsets: the Coverage job's gives that shard less, each target once" "$WORK/offset.txt" 1 "t2_test |t1_test t3_test "
expect "offsets: the committed weights give one to Coverage's shard 1, which runs the library tests" 0 grep -E '^@coverage_shard1 [1-9]' "$ROOT/.config/ci-test-weights.txt"

}

# What the three groups after it read: made up budgets and weights, and the
# functions that write a shard's timings.
time_budget_fixtures() {
cat > "$WORK/budgets.txt" <<'EOF'
# made up
target 60
shard 1200
suite_tolerance 5
drift 2
index_min 5
shard4 1400
shard_wall 2000
test_block 2
target_block 2
own_tolerance 10
suite_cap 5000
suite 5000 | an older baseline
suite 4000 | the baseline: the last line wins
EOF
cat > "$WORK/tallow.txt" <<'EOF'
trovato-kernel::slow_test one_slow_test | 40 | a test entry, which the target budget ignores
@target trovato-kernel::big_test | 100 | made up
EOF
cat > "$WORK/tweights.txt" <<'EOF'
@default 10
@per_target 3
@shard1 100
trovato-kernel::a_test 40
trovato-kernel::b_test 20
trovato-kernel::small_test 2
EOF
tb() { BUDGETS="$WORK/budgets.txt" ALLOW="$WORK/tallow.txt" WEIGHTS="$WORK/tweights.txt" "$ROOT/scripts/ci-time-budgets.sh" "$@"; }
tb_has() { # tb_has <name> <text>: the last run's output contains the text
  if grep -qF -- "$2" "$WORK/out"; then pass "$1"; else fail "$1"; echo "     wanted: $2"; sed 's/^/     got:    /' "$WORK/out"; fi
}

# A shard: pass-N.txt, pass-N.time and cache-hit.txt, as the artifact holds them.
mkshard() { # mkshard <dir> <pass 1 s> <pass 2 s> <cache-hit> <a_test s> <b_test s> <small_test s>
  mkdir -p "$1"
  echo "$2" > "$1/pass-1.time"; echo "$3" > "$1/pass-2.time"; echo "$4" > "$1/cache-hit.txt"
  printf 'trovato-kernel::a_test %s\ntrovato-kernel::b_test %s\ntrovato-kernel::small_test %s\n' "$5" "$6" "$7" > "$1/pass-1.txt"
  cp "$1/pass-1.txt" "$1/pass-2.txt"
}

# The suite: every shard's test time over both passes, divided by its runner
# index (the median of measured over weighted time across its targets weighed
# at index_min or more), against the last baseline line. Six targets weighed
# at 10 s each, 5 s a pass on the reference runner: 60 s a shard, 240 s in all.
cat > "$WORK/sbudgets.txt" <<'EOF'
target 60
shard 1200
shard4 1400
shard_wall 2000
drift 2
suite_tolerance 5
index_min 5
test_block 2
target_block 2
own_tolerance 10
suite_cap 300
suite 300 | an older baseline
suite 240 | the baseline: the last line wins
EOF
{ echo "@default 10"; for i in 1 2 3 4 5 6; do echo "trovato-kernel::t${i}_test 10"; done; echo "trovato-kernel::tiny_test 1"; } > "$WORK/sweights.txt"
sb() { BUDGETS="$WORK/sbudgets.txt" WEIGHTS="$WORK/sweights.txt" "$ROOT/scripts/ci-time-budgets.sh" "$@"; }
mksuite() { # mksuite <dir> <seconds a pass for t1> <for t2 to t6> [<extra target> <seconds a pass>]
  mkdir -p "$1"
  echo 600 > "$1/pass-1.time"; echo 300 > "$1/pass-2.time"; echo true > "$1/cache-hit.txt"
  { echo "trovato-kernel::t1_test $2"; for i in 2 3 4 5 6; do echo "trovato-kernel::t${i}_test $3"; done
    if [ -n "${4:-}" ]; then echo "trovato-kernel::$4 $5"; fi; } > "$1/pass-1.txt"
  cp "$1/pass-1.txt" "$1/pass-2.txt"
}

# A shard of one pass (B575bx).
mkone() { # mkone <dir> <pass s> <a_test s> [<again a_test s>]: b_test 10 s, small_test 1 s
  rm -rf "$1"; mkdir -p "$1"
  echo 1 > "$1/passes.txt"; echo "$2" > "$1/pass-1.time"; echo true > "$1/cache-hit.txt"
  printf 'trovato-kernel::a_test %s\ntrovato-kernel::b_test 10\ntrovato-kernel::small_test 1\n' "$3" > "$1/pass-1.txt"
  printf 'trovato-kernel::a_test the test %s\ntrovato-kernel::b_test one 10\ntrovato-kernel::small_test one 1\n' "$3" > "$1/pass-1.tests"
  : > "$1/again.list"
  if [ -n "${4:-}" ]; then
    echo "trovato-kernel::a_test" > "$1/again.list"
    echo "trovato-kernel::a_test $4" > "$1/again.txt"
    echo "trovato-kernel::a_test the test $4" > "$1/again.tests"
  fi
}
O="$WORK/one"
tslow() { ALLOW="$WORK/tallow.txt" BUDGETS="$WORK/budgets.txt" WEIGHTS="$WORK/tweights.txt" "$ROOT/scripts/ci-slow-tests.sh" "$1/pass-1.tests" "$1/pass-2.tests"; }
ttarget() { tb target "$1/pass-1.tests" "$1/pass-2.tests"; }
}

time_budgets_cases() {
# ── ci-time-budgets.sh ───────────────────────────────────────────────────────

time_budget_fixtures

# Per target: its tests' own times, twice those of its faster pass.
printf 'trovato-kernel::a_test one 15.0\ntrovato-kernel::a_test two 10.0\ntrovato-kernel::big_test one 90.0\n' > "$WORK/p1.tests"
cp "$WORK/p1.tests" "$WORK/p2.tests"
expect "target: 50 s of tests over both passes, and an allowlisted 180 s, pass" 0 tb target "$WORK/p1.tests" "$WORK/p2.tests"
printf 'trovato-kernel::a_test one 15.0\ntrovato-kernel::a_test two 10.0\ntrovato-kernel::a_test three 6.0\n' > "$WORK/p1-over.tests"
expect "target: 31 s in one pass, 56 s with the other, passes" 0 tb target "$WORK/p1-over.tests" "$WORK/p2.tests"
# Three tests, none slow, that each run beside the others: the gate counts
# all three, not the wall time they share.
printf 'trovato-kernel::a_test one 15.0\ntrovato-kernel::a_test two 10.0\ntrovato-kernel::a_test new_1 4.0\ntrovato-kernel::a_test new_2 4.0\ntrovato-kernel::a_test new_3 3.0\n' > "$WORK/p1-over.tests"
expect "target: 36 s in each pass, 72 s of tests, fails in a change to its file" 1 changing $KT/a_test.rs -- tb target "$WORK/p1-over.tests" "$WORK/p1-over.tests"
tb_has "target: and says the file was changed here" "its file was changed here"
tb_has "target: the failure names the target and the line to add" "@target trovato-kernel::a_test | 72.0 | <why it cannot be faster>"
tb_has "target: the failure names the file" ".config/slow-tests.txt"
expect "target: the same 72 s that nobody changed warns" 0 tb target "$WORK/p1-over.tests" "$WORK/p1-over.tests"
tb_has "target: with its name, its time and its limit" "::warning::trovato-kernel::a_test took 72.0 s of test time over both passes, over the 60 s target budget"
tb_has "target: and where it blocks" "it blocks only over 120 s"
a_target() { echo "trovato-kernel::a_test one $1" > "$WORK/at.tests"; }
a_target 30
expect "target: 60 s, its limit, passes" 0 tb target "$WORK/at.tests" "$WORK/at.tests"
if grep -q "::warning::" "$WORK/out"; then fail "target: and is quiet"; else pass "target: and is quiet"; fi
a_target 33
expect "target: 66 s, a tenth over, passes in a change to its file" 0 changing $KT/a_test.rs -- tb target "$WORK/at.tests" "$WORK/at.tests"
tb_has "target: and a follow-up is owed" "a follow-up pull request is owed to make it faster"
a_target 33.01
expect "target: 66.02 s fails there" 1 changing $KT/a_test.rs -- tb target "$WORK/at.tests" "$WORK/at.tests"
expect "target: and when the changed files cannot be read" 1 env TIME_LIMITS_CHANGED="$WORK/no-such-list" BUDGETS="$WORK/budgets.txt" ALLOW="$WORK/tallow.txt" "$ROOT/scripts/ci-time-budgets.sh" target "$WORK/at.tests" "$WORK/at.tests"
a_target 60
expect "target: 120 s, twice its limit, nobody changed passes" 0 tb target "$WORK/at.tests" "$WORK/at.tests"
a_target 60.01
expect "target: 120.02 s fails, whoever changed it" 1 tb target "$WORK/at.tests" "$WORK/at.tests"
tb_has "target: at the blocking line" "over the 120 s line where that blocks"
printf 'trovato-kernel::big_test one 120.0\n' > "$WORK/p1-big.tests"
expect "target: an allowlisted target over twice its time warns" 0 tb target "$WORK/p1-big.tests" "$WORK/p1-big.tests"
tb_has "target: and blocks at twice that" "it blocks only over 400 s"
expect "target: and fails in a change to its file" 1 changing $KT/big_test.rs -- tb target "$WORK/p1-big.tests" "$WORK/p1-big.tests"
tb_has "target: and says what to write" "@target trovato-kernel::big_test | 240.0 | <reason>"
printf 'trovato-kernel::big_test one 201.0\n' > "$WORK/p1-bigger.tests"
expect "target: an allowlisted target of 402 s fails, whoever changed it" 1 tb target "$WORK/p1-bigger.tests" "$WORK/p1-bigger.tests"
# One slow pass is the runner's or a neighbour's, not the code's: the
# faster pass is what the target costs (B575a). 36 s and 25 s is 50 s.
expect "target: one pass of 36 s and one of 25 s passes, twice the faster" 0 tb target "$WORK/p1-over.tests" "$WORK/p2.tests"
expect "target: an allowlisted target slow in one pass only passes" 0 tb target "$WORK/p1-big.tests" "$WORK/p2.tests"
# The slower pass on its own, against the number for both.
a_target 61; cp "$WORK/at.tests" "$WORK/at61.tests"; a_target 10
expect "target: a slower pass of 61 s nobody changed warns" 0 tb target "$WORK/at61.tests" "$WORK/at.tests"
tb_has "target: as the slower pass" "::warning::trovato-kernel::a_test took 61.0 s of test time in its slower pass alone"
a_target 67; cp "$WORK/at.tests" "$WORK/at67.tests"; a_target 32
expect "target: a slower pass of 67 s fails in a change to its file, whatever the faster one" 1 changing $KT/a_test.rs -- tb target "$WORK/at67.tests" "$WORK/at.tests"
a_target 121; cp "$WORK/at.tests" "$WORK/at121.tests"; a_target 10
expect "target: a slower pass of 121 s fails, whoever changed it" 1 tb target "$WORK/at121.tests" "$WORK/at.tests"
printf 'trovato-kernel::slow_test one_slow_test 70.0\n' > "$WORK/p1-test.tests"
expect "target: a test's allowlist entry does not cover its target" 1 tb target "$WORK/p1-test.tests" "$WORK/p1-test.tests"
printf 'trovato-kernel::a_test with spaces in its name 70.0\n' > "$WORK/p1-spaces.tests"
expect "target: a test name with spaces is read by its last field" 1 tb target "$WORK/p1-spaces.tests" "$WORK/p1-spaces.tests"
tb_has "target: and counted whole" "@target trovato-kernel::a_test | 140.0 |"
printf 'trovato-kernel::a_test one 30.01\n' > "$WORK/p1-edge.tests"
printf 'trovato-kernel::a_test one 30.01\n' > "$WORK/p2-edge.tests"
expect "target: 60.02 s against 60 warns, though it prints as 60.0" 0 tb target "$WORK/p1-edge.tests" "$WORK/p2-edge.tests"
printf '\n\n' > "$WORK/blank.tests"
tb_has "target: and it does" "::warning::trovato-kernel::a_test took 60.0 s"
expect "target: reports of blank lines fail" 1 tb target "$WORK/blank.tests" "$WORK/blank.tests"
printf 'trovato-kernel::a_test one unavailable\n' > "$WORK/junk.tests"
expect "target: a line whose time is not a number fails" 1 tb target "$WORK/p1.tests" "$WORK/junk.tests"
printf 'trovato-kernel::a_test\n' > "$WORK/short.tests"
expect "target: a line with no time fails" 1 tb target "$WORK/p1.tests" "$WORK/short.tests"
printf '@target trovato-kernel::a_test | 200 |   \n' > "$WORK/noreason-allow.txt"
printf 'trovato-kernel::a_test one 50.0\n' > "$WORK/a50.tests"
expect "target: an @target line without a reason fails" 1 env ALLOW="$WORK/noreason-allow.txt" BUDGETS="$WORK/budgets.txt" "$ROOT/scripts/ci-time-budgets.sh" target "$WORK/a50.tests" "$WORK/a50.tests"
tb_has "target: and says it is malformed" "malformed @target line"
expect "target: a missing report fails" 1 tb target "$WORK/p1.tests" "$WORK/no-such-pass-2.tests"
: > "$WORK/empty.tests"
expect "target: an empty report fails" 1 tb target "$WORK/p1.tests" "$WORK/empty.tests"

mkshard "$WORK/s/under" 700 300 true 20 10 1
expect "shard: 1000 s of passes inside 1200 passes" 0 tb shard "$WORK/s/under" 1
tb_has "shard: it lists the shard's targets" "40.0 s  trovato-kernel::a_test"
tb_has "shard: and the building" "pass 1: 700 s, of which 669 s building, linking and setting up"
mkshard "$WORK/s/over" 900 400 true 20 10 1
expect "shard: 1300 s warns" 0 tb shard "$WORK/s/over" 1
tb_has "shard: with its time and its limit" "::warning::this shard spent 1300 s normalized in its integration passes, over shard 1's 1200 s budget in .config/ci-budgets.txt"
tb_has "shard: and where it blocks" "It blocks only over the 2000 s of wall time"
mkshard "$WORK/s/edge" 900 300 true 20 10 1
expect "shard: 1200 s passes" 0 tb shard "$WORK/s/edge" 1
tb_has "shard: and is quiet" "inside the shard budget."
mkshard "$WORK/s/wall" 1500 500 true 20 10 1
expect "shard: 2000 s of wall time still passes" 0 tb shard "$WORK/s/wall" 1
mkshard "$WORK/s/wall" 1500 501 true 20 10 1
expect "shard: 2001 s of wall time fails" 1 tb shard "$WORK/s/wall" 1
tb_has "shard: the failure lists the most expensive targets" "40.0 s  trovato-kernel::a_test"
expect "shard: shard 4 is held to its own shard4 line" 0 tb shard "$WORK/s/over" 4
tb_has "shard: and says so" "against shard 4's 1400 s budget"
expect "shard: a shard number is required" 1 tb shard "$WORK/s/over"
mkshard "$WORK/s/cold" 900 400 false 20 10 1
expect "shard: 1300 s with no exact cache is reported, not failed" 0 tb shard "$WORK/s/cold" 1
tb_has "shard: and says why" "restored no exact cache"
mkdir -p "$WORK/s/nested/ci-timings"
mkshard "$WORK/s/nested/ci-timings" 900 400 true 20 10 1
expect "shard: an artifact that kept target/'s layout is read too" 0 tb shard "$WORK/s/nested" 1
tb_has "shard: and its time" "::warning::this shard spent 1300 s normalized"
mkshard "$WORK/s/notime" 700 300 true 20 10 1; rm "$WORK/s/notime/pass-2.time"
expect "shard: a missing pass time fails" 1 tb shard "$WORK/s/notime" 1
mkshard "$WORK/s/emptytime" 700 300 true 20 10 1; : > "$WORK/s/emptytime/pass-1.time"
expect "shard: an empty pass time fails" 1 tb shard "$WORK/s/emptytime" 1
mkshard "$WORK/s/junk" 700 300 true 20 10 1; echo soon > "$WORK/s/junk/pass-1.time"
expect "shard: a pass time that is not a number fails" 1 tb shard "$WORK/s/junk" 1
mkshard "$WORK/s/nocache" 900 400 true 20 10 1; rm "$WORK/s/nocache/cache-hit.txt"
expect "shard: over budget with no cache report fails" 1 tb shard "$WORK/s/nocache" 1
mkshard "$WORK/s/unknown" 900 400 unknown 20 10 1
expect "shard: over budget with a cache result that is neither true nor false fails" 1 tb shard "$WORK/s/unknown" 1
mkshard "$WORK/s/nopass" 700 300 true 20 10 1; rm "$WORK/s/nopass/pass-2.txt"
expect "shard: a missing pass report fails" 1 tb shard "$WORK/s/nopass" 1

# Weights drift, over every shard.
mkshard "$WORK/d/1" 700 300 true 20 10 1
mkshard "$WORK/d/2" 700 300 true 20 10 1
mkdir -p "$WORK/run"
cp -R "$WORK/d/1" "$WORK/run/test-timings-shard-1"
expect "refresh: complete one shard matrix" 0 scripts/ci-complete-timings.sh "$WORK/run" 1
expect "refresh: missing second shard" 1 scripts/ci-complete-timings.sh "$WORK/run" 2
rm "$WORK/run/test-timings-shard-1/pass-2.txt"
expect "refresh: missing pass" 1 scripts/ci-complete-timings.sh "$WORK/run" 1
cp "$WORK/d/1/pass-1.txt" "$WORK/run/test-timings-shard-1/pass-2.txt"
echo 2 > "$WORK/run/test-timings-shard-1/passes.txt"
expect "refresh: a shard that says both passes" 0 scripts/ci-complete-timings.sh "$WORK/run" 1
echo 1 > "$WORK/run/test-timings-shard-1/passes.txt"
expect "refresh: a shard of one pass is refused, even beside a second report" 1 scripts/ci-complete-timings.sh "$WORK/run" 1
rm "$WORK/run/test-timings-shard-1/pass-2.txt"
expect "refresh: a shard of one pass is refused" 1 scripts/ci-complete-timings.sh "$WORK/run" 1
expect "refresh: and gives the weights no sample" 1 env BUDGETS="$WORK/budgets.txt" WEIGHTS="$WORK/tweights.txt" "$ROOT/scripts/ci-refresh-weights.sh" "$WORK/run/test-timings-shard-1"
tb_has "refresh: and says why" "the weights come from runs of both"
expect "refresh dispatches CI" 0 grep -F 'gh workflow run ci.yml --ref "$BRANCH" -f runs=0' .github/workflows/refresh-weights.yml
expect "refresh dispatches flake gate" 0 grep -F 'gh workflow run flake-gate.yml --ref "$BRANCH"' .github/workflows/refresh-weights.yml
expect "gate step preserves failure outcome" 0 grep -F "steps.gate.outcome == 'failure'" .github/workflows/flake-gate.yml
expect "drift: targets near their weights pass" 0 tb drift "$WORK/d/1"
mkshard "$WORK/d/far" 700 300 true 45 10 1
expect "drift: 90 s against a weight of 40 warns" 0 tb drift "$WORK/d/far"
tb_has "drift: and says so" "::warning::trovato-kernel::a_test measured 90.0 s"
expect "drift: and never fails, in a change to its file either" 0 changing $KT/a_test.rs -- tb drift "$WORK/d/far"
tb_has "drift: the warning gives the main refresh candidate" "Main refresh candidate: trovato-kernel::a_test 90.0"
tb_has "drift: and the file" ".config/ci-test-weights.txt"
mkshard "$WORK/d/fast" 700 300 true 8 10 1
expect "drift: 16 s against a weight of 40 warns too" 0 tb drift "$WORK/d/fast"
tb_has "drift: by name" "::warning::trovato-kernel::a_test measured 16.0 s"
mkshard "$WORK/d/small" 700 300 true 20 10 6
expect "drift: 12 s against a weight of 2 is within @default of it and passes" 0 tb drift "$WORK/d/small"
mkshard "$WORK/d/new" 700 300 true 20 10 1
echo "trovato-kernel::new_test 11.0" >> "$WORK/d/new/pass-1.txt"; echo "trovato-kernel::new_test 11.0" >> "$WORK/d/new/pass-2.txt"
expect "drift: an unlisted target over twice @default passes" 0 tb drift "$WORK/d/1" "$WORK/d/new"
tb_has "drift: notice names the target and time" "::notice::trovato-kernel::new_test measured 22.0 s"
expect "refresh: calibrated median of both passes" 0 env BUDGETS="$WORK/budgets.txt" WEIGHTS="$WORK/tweights.txt" "$ROOT/scripts/ci-refresh-weights.sh" "$WORK/d/fast" "$WORK/d/new" "$WORK/d/far"
tb_has "refresh: median" "trovato-kernel::a_test 40.0"
tb_has "refresh: new target" "trovato-kernel::new_test 22.0"
tb_has "refresh: preserves directives" "@per_target 3"
mkshard "$WORK/d/new2" 700 300 true 20 10 1
echo "trovato-kernel::new_test 9.0" >> "$WORK/d/new2/pass-1.txt"; echo "trovato-kernel::new_test 9.0" >> "$WORK/d/new2/pass-2.txt"
expect "drift: an unlisted target under twice @default passes" 0 tb drift "$WORK/d/new2"
# Drift is judged at the runner index: six targets weighed at 40 s, on a
# runner 1.5 times slower (60 s each), and one at 108 s, 2.7 times its
# weight, which is 72 s and 1.8 times at the index.
{ echo "@default 10"; for i in 1 2 3 4 5 6; do echo "trovato-kernel::w${i}_test 40"; done; } > "$WORK/dweights.txt"
mkdrift() { # mkdrift <dir> <seconds a pass for w1> <for w2 to w6>
  mkdir -p "$1"; echo 600 > "$1/pass-1.time"; echo 300 > "$1/pass-2.time"; echo true > "$1/cache-hit.txt"
  { echo "trovato-kernel::w1_test $2"; for i in 2 3 4 5 6; do echo "trovato-kernel::w${i}_test $3"; done; } > "$1/pass-1.txt"
  cp "$1/pass-1.txt" "$1/pass-2.txt"
}
db() { BUDGETS="$WORK/budgets.txt" WEIGHTS="$WORK/dweights.txt" "$ROOT/scripts/ci-time-budgets.sh" "$@"; }
mkdrift "$WORK/d/slowrunner" 54 30
expect "drift: 2.7 times its weight on a runner 1.5 times slower is 1.8 times at the index, and passes" 0 db drift "$WORK/d/slowrunner"
if grep -q "::warning::" "$WORK/out"; then fail "drift: and is quiet"; else pass "drift: and is quiet"; fi
mkdrift "$WORK/d/outlier" 50 20
expect "drift: 2.5 times its weight with the others on theirs warns" 0 db drift "$WORK/d/outlier"
tb_has "drift: and gives the line at the index" "Main refresh candidate: trovato-kernel::w1_test 100.0"
expect "drift: a missing shard fails" 1 tb drift "$WORK/d/1" "$WORK/d/no-such-shard"
mkshard "$WORK/d/with space" 700 300 true 45 10 1
expect "drift: a directory with a space in its name is one directory" 0 tb drift "$WORK/d/with space"
tb_has "drift: and is read" "Main refresh candidate: trovato-kernel::a_test 90.0"
mkshard "$WORK/d/junk" 700 300 true 20 10 1; echo "trovato-kernel::a_test soon" >> "$WORK/d/junk/pass-2.txt"
expect "drift: a line whose time is not a number fails" 1 tb drift "$WORK/d/junk"

mksuite "$WORK/u/1" 5 5
expect "suite: 240 s of tests at index 1 against a 240 s baseline passes" 0 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1
tb_has "suite: it prints each shard's index" "shard 1: 60 s of tests, runner index 1.000 (from 6 targets), 60 s normalized"
mksuite "$WORK/u/slow" 6.5 6.5
expect "suite: a runner 30% slower on every target passes" 0 sb suite "$WORK"/u/1 "$WORK"/u/slow "$WORK"/u/slow "$WORK"/u/1
tb_has "suite: its index says so" "runner index 1.300"
tb_has "suite: and it is normalized away" "the suite: 240 s of normalized test time"
mksuite "$WORK/u/new" 5 5 new_test 7.5
expect "suite: a new target adding 15 s, 6.3%, warns" 0 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/new
tb_has "suite: with its time and its limit" "::warning::the suite's tests took 255 s of normalized test time, +6.2% over the 240 s baseline in .config/ci-budgets.txt"
tb_has "suite: and where it blocks" "It blocks only over the 300 s cap"
mksuite "$WORK/u/atcap" 5 5 new_test 30
expect "suite: 300 s, its cap, passes" 0 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/atcap
mksuite "$WORK/u/overcap" 5 5 new_test 30.5
expect "suite: 301 s fails, whoever changed what" 1 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/overcap
tb_has "suite: over the cap" "::error::the suite's tests took 301 s of normalized test time, over the 300 s cap"
tb_has "suite: and an agent asks" "it never raises the cap or writes the owner's approval on its own"
{ cat "$WORK/sbudgets.txt"; echo "suite 400 | a later baseline"; } > "$WORK/later.txt"
expect "suite: a later baseline does not move the cap" 1 env BUDGETS="$WORK/later.txt" WEIGHTS="$WORK/sweights.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/overcap
grep -v '^suite_cap ' "$WORK/sbudgets.txt" > "$WORK/nocap.txt"
expect "suite: no cap fails" 1 env BUDGETS="$WORK/nocap.txt" WEIGHTS="$WORK/sweights.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$WORK"/u/1
mksuite "$WORK/u/newslow" 6.5 6.5 new_test 9.75
expect "suite: the same new target on a slow runner warns too" 0 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/newslow
tb_has "suite: at the same total" "::warning::the suite's tests took 255 s"
mksuite "$WORK/u/small" 5 5 new_test 5
expect "suite: a new target adding 10 s, 4.2%, passes" 0 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/small
mksuite "$WORK/u/one" 12.5 5
expect "suite: one target 15 s slower does not move the index, and warns" 0 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/one
tb_has "suite: its shard's index stays 1" "shard 4: 75 s of tests, runner index 1.000"
tb_has "suite: as a warning" "::warning::the suite's tests took 255 s"
mkdir -p "$WORK/u/few"; echo 600 > "$WORK/u/few/pass-1.time"; echo 300 > "$WORK/u/few/pass-2.time"; echo true > "$WORK/u/few/cache-hit.txt"
printf 'trovato-kernel::t1_test 10\ntrovato-kernel::t2_test 10\ntrovato-kernel::tiny_test 30\n' > "$WORK/u/few/pass-1.txt"; cp "$WORK/u/few/pass-1.txt" "$WORK/u/few/pass-2.txt"
expect "suite: a shard with fewer than five indexed targets runs at index 1" 0 sb suite "$WORK"/u/few
tb_has "suite: and says from how many" "runner index 1.000 (from 2 targets)"
mksuite "$WORK/u/fast" 4 4
expect "suite: a fast runner passes" 0 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/fast
tb_has "suite: normalized, a fast runner is not under the baseline" "the suite: 240 s of normalized test time"
mksuite "$WORK/u/less" 5 5; printf 'trovato-kernel::t1_test 5\ntrovato-kernel::t2_test 5\ntrovato-kernel::t3_test 5\ntrovato-kernel::t4_test 5\ntrovato-kernel::t5_test 5\n' > "$WORK/u/less/pass-1.txt"; cp "$WORK/u/less/pass-1.txt" "$WORK/u/less/pass-2.txt"
expect "suite: fewer tests pass" 0 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/less
tb_has "suite: and says the baseline may be lowered" "may lower it with a new line, suite 230 |"
expect "suite: a missing shard fails" 1 sb suite "$WORK"/u/1 "$WORK/u/no-such-shard"
mksuite "$WORK/u/9" 5 5; : > "$WORK/u/9/pass-2.time"
expect "suite: an empty pass time fails" 1 sb suite "$WORK"/u/1 "$WORK/u/9"

mksuite "$WORK/u/10" 5 5; : > "$WORK/u/10/pass-2.txt"
expect "suite: an empty timings report fails" 1 sb suite "$WORK"/u/1 "$WORK/u/10"
grep -v '^index_min' "$WORK/sbudgets.txt" > "$WORK/noindex.txt"
expect "suite: no index_min line fails" 1 env BUDGETS="$WORK/noindex.txt" WEIGHTS="$WORK/sweights.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$WORK"/u/1
printf 'target 60\nshard 1200\nsuite_tolerance 5\nindex_min 5\ndrift 2\nsuite 4000\n' > "$WORK/noreason.txt"
expect "suite: a baseline line without a reason fails" 1 env BUDGETS="$WORK/noreason.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$WORK"/u/1
printf 'target 60\nshard 1200\nsuite_tolerance 5.9.9\nindex_min 5\ndrift 2\nsuite 4000 | made up\n' > "$WORK/badnum.txt"
expect "budgets: a tolerance that is not a number fails" 1 env BUDGETS="$WORK/badnum.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$WORK"/u/1
printf 'target 60\nshard 1200\nsuite_tolerance 5\nindex_min 5\ndrift 2\n' > "$WORK/nobase.txt"
expect "suite: no baseline fails" 1 env BUDGETS="$WORK/nobase.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$WORK"/u/1
printf 'shard 1200\n' > "$WORK/notarget.txt"
expect "target: no target budget fails" 1 env BUDGETS="$WORK/notarget.txt" "$ROOT/scripts/ci-time-budgets.sh" target "$WORK/p1.tests"

mkshard "$WORK/u/7" 910 300 false 20 10 1
expect "summary: a table of the shards and the suite" 0 sb summary "$WORK"/u/1 "$WORK"/u/slow "$WORK"/u/1 "$WORK"/u/7
tb_has "summary: a shard's row" "| 3 | 900 s | 900 s | 1200 s | 75% | yes | 60 s | 1.000 | 60 s |"
tb_has "summary: a slow runner's row" "| 2 | 882 s | 900 s | 1200 s | 74% | yes | 78 s | 1.300 | 60 s |"
tb_has "summary: an unindexed shard's row, against shard 4's own line" "| 4 | 1210 s | 1210 s | 1400 s | 86% | no | 62 s | 1.000 | 62 s |"
tb_has "summary: the suite's row" "| All | | 3910 s | | | | | | 242 s: +0.8% against the 240 s baseline, warns over 252 s, fails over 300 s |"
expect "summary: a missing shard fails" 1 sb summary "$WORK"/u/1 "$WORK/u/no-such-shard"

# The repository's budgets file: every gate reads its own number from it.
real() { BUDGETS="$ROOT/.config/ci-budgets.txt" WEIGHTS="$WORK/tweights.txt" "$ROOT/scripts/ci-time-budgets.sh" "$@"; }
expect "budgets: the repository's file has a target budget" 0 real target "$WORK/p1-edge.tests" "$WORK/p2-edge.tests"
expect "budgets: the repository's file has a shard budget" 0 real shard "$WORK/s/under" 1
# Since B219 no shard builds anything, so none has a `shard<N>` line of its
# own (shard 4's 1300 s was for building the kernel library): every shard
# reads the one `shard` budget.
expect "budgets: the repository's file has shard 4's budget" 0 real shard "$WORK/s/under" 4
repo_shard=$(awk '{ sub(/#.*/, "") } $1 == "shard" { v = $2 } END { print v }' "$ROOT/.config/ci-budgets.txt")
if grep -q "against shard 4's ${repo_shard} s budget" "$WORK/out"; then pass "budgets: shard 4 reads the one shard budget"; else fail "budgets: shard 4 reads the one shard budget (${repo_shard} s)"; sed 's/^/     /' "$WORK/out"; fi
if grep -Eq '^shard[0-9]+[[:space:]]' "$ROOT/.config/ci-budgets.txt"; then fail "budgets: no shard has a budget line of its own"; else pass "budgets: no shard has a budget line of its own"; fi
expect "budgets: the repository's file has a drift factor" 0 real drift "$WORK/d/1"
expect "budgets: the repository's file has a suite baseline, tolerance and index_min" 0 real suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1
expect "budgets: the repository's file makes a summary" 0 real summary "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1
for key in target shard drift suite_tolerance index_min target_block own_tolerance suite_cap; do
  grep -v "^$key " "$ROOT/.config/ci-budgets.txt" > "$WORK/missing-$key.txt"
done
expect "budgets: without its target line the target gate fails" 1 env BUDGETS="$WORK/missing-target.txt" "$ROOT/scripts/ci-time-budgets.sh" target "$WORK/p1.tests"
expect "budgets: without its target_block line the target gate fails" 1 env BUDGETS="$WORK/missing-target_block.txt" "$ROOT/scripts/ci-time-budgets.sh" target "$WORK/p1.tests"
expect "budgets: without its own_tolerance line the target gate fails" 1 env BUDGETS="$WORK/missing-own_tolerance.txt" "$ROOT/scripts/ci-time-budgets.sh" target "$WORK/p1.tests"
expect "budgets: without its suite_cap line the suite gate fails" 1 env BUDGETS="$WORK/missing-suite_cap.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$WORK"/u/1
expect "budgets: without its drift line the drift gate fails" 1 env BUDGETS="$WORK/missing-drift.txt" WEIGHTS="$WORK/tweights.txt" "$ROOT/scripts/ci-time-budgets.sh" drift "$WORK/d/1"
expect "budgets: without its suite_tolerance line the suite gate fails" 1 env BUDGETS="$WORK/missing-suite_tolerance.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$WORK"/u/1
expect "budgets: without its index_min line the suite gate fails" 1 env BUDGETS="$WORK/missing-index_min.txt" "$ROOT/scripts/ci-time-budgets.sh" suite "$WORK"/u/1
}

time_limits_cases() {
# ── ci-check-budget-raises.sh ────────────────────────────────────────────────
# A repository of its own, whose base has these numbers.
BR="$WORK/raises"
mkdir -p "$BR/.config"
g() { git -C "$BR" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false "$@"; }
raises_base() {
  printf '%s\n' "# made up" "target 150" "shard 1100" "shard_wall 1500" "own_tolerance 10" "suite_cap 6919" "" "suite 5000 | older" "suite 5535 | 2026-12-29, a run: why"
}
raises_base > "$BR/.config/ci-budgets.txt"
g init -q -b main; g add .; g commit -q -m base
raises() { # raises <name> <0|1> <sed expression, or + and a line to add>
  raises_base > "$BR/.config/ci-budgets.txt"
  case "$3" in
    +*) echo "${3#+}" >> "$BR/.config/ci-budgets.txt" ;;
    *) sed "$3" "$BR/.config/ci-budgets.txt" > "$WORK/next"; mv "$WORK/next" "$BR/.config/ci-budgets.txt" ;;
  esac
  expect "raises: $1" "$2" env BUDGETS_REPO="$BR" "$ROOT/scripts/ci-check-budget-raises.sh" main
}
raised() { if grep -qF -- "$2" "$WORK/out"; then pass "raises: $1"; else fail "raises: $1"; sed 's/^/     /' "$WORK/out"; fi; }
raises "nothing changed" 0 ''
raises "a higher baseline" 1 '+suite 5800 | 2026-12-30, a run: my tests are worth it'
raised "says which and from what" "suite raised from 5535 to 5800"
raised "and that an agent asks" "an agent never writes that phrase on its own"
raises "a higher baseline the owner approved" 0 '+suite 5800 | 2026-12-30, a run: why; approved by the owner 2026-12-30'
raises "a lower baseline" 0 '+suite 5400 | 2026-12-30, a run: tests made faster'
raises "a higher cap" 1 's/^suite_cap .*/suite_cap 7500/'
raises "a higher cap the owner approved" 0 's/^suite_cap .*/suite_cap 7500 # approved by the owner 2027-01-02/'
raises "a lower cap" 0 's/^suite_cap .*/suite_cap 6000/'
raises "a higher target limit" 1 's/^target .*/target 151/'
raises "a lower target limit" 0 's/^target .*/target 140/'
raises "a higher shard ceiling" 1 's/^shard_wall .*/shard_wall 1501/'
raises "more room for a change's own tests" 1 's/^own_tolerance .*/own_tolerance 11/'
raises "an approval without a date" 1 's/^target .*/target 151 # approved by the owner/'
raises "an approval on another line" 1 's/^target .*/# approved by the owner 2026-12-30\ntarget 151/'
raises "a shard line of its own over the shard limit" 1 '+shard3 1200'
raises "a shard line of its own under it" 0 '+shard3 1000'
raises "a new number" 0 '+other 5'
raises "a value that is no number" 1 's/^target .*/target lots/'
raises "a cap hidden behind a line the gates do not read" 1 's/^suite_cap .*/suite_cap 8000\
suite_cap|6919/'
raises "a target limit hidden the same way" 1 's/^target .*/target 200\
target|150/'
raises "a cap with its number behind a comment" 1 's/^suite_cap .*/suite_cap 8000#|6919/'
raises "a changed comment" 0 's/^# made up/# made up again/'
expect "raises: a base that is not a commit" 1 env BUDGETS_REPO="$BR" "$ROOT/scripts/ci-check-budget-raises.sh" no-such-commit
printf 'target 200 # approved by the owner 2026-12-01\n' > "$BR/.config/ci-budgets.txt"; g commit -q -a -m approved
printf 'target 250 # approved by the owner 2026-12-01\n' > "$BR/.config/ci-budgets.txt"
expect "raises: an approval of the number before it" 1 env BUDGETS_REPO="$BR" "$ROOT/scripts/ci-check-budget-raises.sh" main
rm "$BR/.config/ci-budgets.txt"
expect "raises: no budgets file" 1 env BUDGETS_REPO="$BR" "$ROOT/scripts/ci-check-budget-raises.sh" main

# ── ci-changed-files.sh ──────────────────────────────────────────────────────
# An origin with `main` two commits past a branch, and the merge commit GitHub
# makes of them; each case a clone of one commit, as CI checks out.
CO="$WORK/origin"; mkdir -p "$CO/scripts"
cp "$ROOT/scripts/ci-changed-files.sh" "$ROOT/scripts/ci-check-budget-raises.sh" "$CO/scripts/"
mkdir "$CO/.config"; echo "target 150" > "$CO/.config/ci-budgets.txt"
g() { git -C "$CO" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false "$@"; }
g init -q -b main; g config uploadpack.allowAnySHA1InWant true; g config uploadpack.allowFilter true
echo 1 > "$CO/kept"; echo 1 > "$CO/theirs"; g add .; g commit -q -m base
g switch -q -c topic; echo 2 > "$CO/ours"; echo 2 > "$CO/kept"; g add .; g commit -q -m ours
g switch -q main; echo 2 > "$CO/theirs"; g commit -q -a -m theirs
g switch -q -c pull; g merge -q --no-edit topic; g switch -q main
echo 3 > "$CO/theirs"; g commit -q -a -m "theirs again"
clone() { rm -rf "$WORK/clone"; git clone -q --depth=1 --branch "$1" "file://$CO" "$WORK/clone"; }
listed() { # listed <name> <wanted, space separated> <variable>...
  local name=$1 want=$2 got; shift 2
  if got=$(env "$@" "$WORK/clone/scripts/ci-changed-files.sh" 2> "$WORK/out") && [ "$(printf '%s' "$got" | tr '\n' ' ' | sed 's/ $//')" = "$want" ]; then pass "changed files: $name"; else fail "changed files: $name (got: $got)"; sed 's/^/     /' "$WORK/out"; fi
}
clone pull; listed "a pull request's are its own, not main's" "kept ours" GITHUB_EVENT_NAME=pull_request GITHUB_REF=refs/pull/1/merge
clone topic; listed "a dispatched run's are its branch's" "kept ours" GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF=refs/heads/topic
# The checkout of the Format job, where an earlier step fetched main's tip.
git -C "$WORK/clone" fetch -q --no-tags --depth=1 origin main
listed "and after an earlier step fetched main" "kept ours" GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF=refs/heads/topic
# The guard without a base finds it itself, in such a checkout too.
for event in "workflow_dispatch refs/heads/topic topic" "pull_request refs/pull/1/merge pull"; do
  set -- $event; clone "$3"
  own() { env GITHUB_EVENT_NAME="$1" GITHUB_REF="$2" "$WORK/clone/scripts/ci-check-budget-raises.sh"; }
  expect "raises: the numbers of the base, on $1" 0 own "$1" "$2"
  echo "target 151" > "$WORK/clone/.config/ci-budgets.txt"
  expect "raises: a raised one, on $1" 1 own "$1" "$2"
  if grep -qF "target raised from 150 to 151" "$WORK/out"; then pass "raises: against the base's number"; else fail "raises: against the base's number"; fi
done
clone main; listed "a push to main has none" "" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main
clone topic; expect "changed files: a pull request's checkout that is no merge fails" 1 env GITHUB_EVENT_NAME=pull_request "$WORK/clone/scripts/ci-changed-files.sh"
clone pull; git -C "$WORK/clone" remote set-url origin "file://$WORK/gone"
expect "changed files: a base that cannot be fetched fails" 1 env GITHUB_EVENT_NAME=pull_request "$WORK/clone/scripts/ci-changed-files.sh"
}

time_issues_cases() {
# ── ci-time-issues.sh ────────────────────────────────────────────────────────
# The lasting growth step on timings CI recorded (run 47930242979, a fixture of
# scripts/ci-time-budgets-test.sh), as runs of one shard, against a `gh` that
# writes nothing: it lists the runs, hands out an older one's timings, and logs
# what it was asked. The medians' and the issues' own cases are unit tests
# (crates/ci-tools/src/time_issues_tests.rs).
FX="$ROOT/scripts/ci-time-budgets-test/target-slow-47930242979"
GHI="$WORK/ghi"; mkdir -p "$GHI/bin"
cat > "$GHI/bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "$*" >> "$GHI/log"
case "$1 $2" in
  "run list") cat "$GHI/runs" ;;
  "run view") echo 1 ;;
  "run download") mkdir -p "$7"; cp -R "$GHI/older" "$7/test-timings-shard-1" ;;
  "issue list") cat "$GHI/issues" ;;
  "issue create") echo "https://github.test/r/issues/1" ;;
esac
STUB
chmod +x "$GHI/bin/gh"
for i in 1 2 3 4 5 6 7 8; do echo "10$i 2026-12-2$((9 - i))T10:00:00Z"; done > "$GHI/runs"
cp -R "$FX/a2/shard-1" "$GHI/older"
slow_target=trovato-kernel::theme_choice_test
sample() { # sample <run> <factor>: a recent run, with one target slower by it
  mkdir -p "$GHI/samples/$1"; cp -R "$FX/a2/shard-1" "$GHI/samples/$1/test-timings-shard-1"
  for f in pass-1.txt pass-2.txt pass-1.tests pass-2.tests; do
    awk -v t="$slow_target" -v f="$2" '$1 == t { $NF = sprintf("%.3f", $NF * f) } { print }' "$FX/a2/shard-1/$f" > "$GHI/samples/$1/test-timings-shard-1/$f"
  done
}
issues() { # issues <name> <0|1> [<flag>]: the step, with an empty log
  : > "$GHI/log"
  expect "issues: $1" "$2" env PATH="$GHI/bin:$PATH" GHI="$GHI" GITHUB_REPOSITORY=o/r BUDGETS="$FX/budgets.txt" WEIGHTS="$FX/weights.txt" \
    ALLOW="$FX/slow-tests.txt" "$ROOT/scripts/ci-time-issues.sh" "$GHI/samples" ${3:+"$3"}
}
asked() { # asked <name> <times> <pattern>: how often gh was asked that
  local n
  n=$(grep -c -- "$3" "$GHI/log" || true)
  if [ "$n" = "$2" ]; then pass "issues: $1"; else fail "issues: $1 ($n times)"; sed 's/^/     /' "$WORK/out" "$GHI/log"; fi
}
says() { if grep -qF -- "$2" "$3"; then pass "issues: $1"; else fail "issues: $1"; echo "     wanted: $2"; sed 's/^/     got:    /' "$3"; fi; }
echo '[]' > "$GHI/issues"
sample 101 2; sample 102 2; sample 103 2
issues "a target over its limit in the median of three runs" 0
asked "opens one issue" 1 "^issue create "
asked "labelled ci-time" 1 "^issue create --label ci-time --title CI time: target $slow_target is over its limit"
says "with what it took before" "- before the slowdown: 119.1 s, the median of 5 runs from 2026-12-21 on; slower since 2026-12-26" "$GHI/log"
says "and what the fix must do" "must bring the time back to 119.1 s or lower" "$GHI/log"
asked "and changes nothing else" 0 "^issue \(edit\|close\|comment\)"
printf '[{"number":7,"title":"CI time: target %s is over its limit","body":"- median: 238.2 s, over"}]\n' "$slow_target" > "$GHI/issues"
issues "the same with that issue open" 0
asked "opens none" 0 "^issue create "
asked "and says nothing on it" 0 "^issue comment "
printf '[{"number":7,"title":"CI time: target %s is over its limit","body":"- median: 200.0 s, over"}]\n' "$slow_target" > "$GHI/issues"
issues "the same when its median rose by a tenth since" 0
asked "comments once" 1 "^issue comment 7 "
asked "and still opens none" 0 "^issue create "
echo '[]' > "$GHI/issues"
issues "a dry run" 0 --dry-run
asked "writes nothing" 0 "^issue "
# Forty tests of 1 s in one pass and 4.25 s in the other: over the target's
# limit in the slower pass alone, as the gate sees it.
rm -r "$GHI/samples"
for i in 101 102 103; do
  sample $i 1; d="$GHI/samples/$i/test-timings-shard-1"
  for p in 1 2; do
    awk -v p=$p 'BEGIN { for (i = 1; i <= 40; i++) printf "trovato-kernel::zz_pass_test t%d %s\n", i, (p == 1 ? "1.000" : "4.250") }' >> "$d/pass-$p.tests"
  done
done
issues "a target over its limit in its slower pass alone, in three runs" 0
asked "opens one issue about it" 1 "^issue create .*CI time: target trovato-kernel::zz_pass_test is over its limit"
says "with the slower pass's time" "- median: 170 s, over the 3 newest" "$GHI/log"
printf '@target trovato-kernel::zz_pass_test | 100 | \n' | cat "$FX/slow-tests.txt" - > "$WORK/badallow.txt"
expect "values: an @target line without a reason fails" 1 env BUDGETS="$FX/budgets.txt" WEIGHTS="$FX/weights.txt" ALLOW="$WORK/badallow.txt" "$ROOT/scripts/ci-time-budgets.sh" values "$GHI/samples/101/test-timings-shard-1"
says "values: and says which" "malformed @target line" "$WORK/out"
expect "values: the same timings without it" 0 env BUDGETS="$FX/budgets.txt" WEIGHTS="$FX/weights.txt" ALLOW="$FX/slow-tests.txt" TIME_LIMITS_CHANGED="$WORK/no-such-list" "$ROOT/scripts/ci-time-budgets.sh" values "$GHI/samples/101/test-timings-shard-1"
if grep -qF "every test counts as changed" "$WORK/out"; then fail "values: asks nobody whose tests they are"; else pass "values: asks nobody whose tests they are"; fi
rm -r "$GHI/samples"; sample 101 2; sample 102 1; sample 103 1
issues "a target over its limit in one run of three" 0
asked "opens none" 0 "^issue "
asked "and reads no history" 0 "^run download "
rm -r "$GHI/samples/103"; sample 101 2; sample 102 2
issues "two usable runs" 0
asked "open none" 0 "^issue "
says "and it says so" "Only 2 usable run(s) of main, and a median takes 3: no issue is opened." "$WORK/out"
rm -r "$GHI/samples"
issues "no timings at all" 0
says "say so too" "Only 0 usable run(s)" "$WORK/out"
sample 101 2; sample 102 2; sample 103 2; : > "$GHI/samples/102/test-timings-shard-1/pass-2.tests"
issues "a recent run whose report is empty fails" 1
asked "and opens none" 0 "^issue create "

# Every workflow that checks out sets git's low speed limits, which make a
# stalled transfer fail so that actions/checkout tries again.
for w in "$ROOT"/.github/workflows/*.yml; do
  grep -q "uses: actions/checkout@" "$w" || continue
  expect "workflows: $(basename "$w") gives up on a stalled checkout" 0 awk '
    /^[a-z]/ { env = ($0 == "env:") }
    env && /^  GIT_HTTP_LOW_SPEED_LIMIT: 1000$/ { a = 1 }
    env && /^  GIT_HTTP_LOW_SPEED_TIME: 60$/ { b = 1 }
    END { exit !(a && b) }' "$w"
done
}

one_pass_cases() {
# ── a shard of one pass (B575bx) ─────────────────────────────────────────────
# `passes.txt` of 1 and no second pass. Limits as above: a test 30 s, a target
# 60, a shard 1200, drift 2 (and @default 10 s), the suite 240 and 5%.

time_budget_fixtures
# Two shards that ran both passes, as the groups beside this one have them.
mkshard "$WORK/d/1" 700 300 true 20 10 1
mksuite "$WORK/u/1" 5 5
mksuite "$WORK/u/new" 5 5 new_test 7.5
# Every gate, in the three states a budget can be in, and with the report
# missing where nothing says one pass.
mkone "$O" 500 20
expect "one pass, slow test: 20 s passes" 0 tslow "$O"
expect "one pass, target: 20 s, 40 s twice, passes" 0 ttarget "$O"
tb_has "one pass, target: and says it counted the pass twice" "one pass, counted twice"
tb_has "one pass, target: which it did" "40.0 s  trovato-kernel::a_test"
expect "one pass, drift: 40 s against a weight of 40 passes" 0 tb drift "$O"
expect "one pass, shard: 500 s, 1000 s twice, passes" 0 tb shard "$O" 1
tb_has "one pass, shard: counted twice" "1000 s normalized against shard 1's 1200 s budget"
expect "one pass: nothing is over" 0 tb over "$O" 1
if [ -s "$WORK/out" ]; then fail "one pass: and nothing is named to run again"; else pass "one pass: and nothing is named to run again"; fi
mkone "$O" 500 45 25
expect "one pass, slow test: 45 s once and 25 s again passes" 0 tslow "$O"
expect "one pass, target: 45 s once and 25 s again passes" 0 ttarget "$O"
tb_has "one pass, target: judged by the faster" "50.0 s  trovato-kernel::a_test"
tb_has "one pass, target: and says which ran again" "run again and judged by the faster run: trovato-kernel::a_test"
expect "one pass, drift: 45 s once and 25 s again passes" 0 tb drift "$O"
mkone "$O" 500 45 46
expect "one pass, slow test: 45 and 46 s warn" 0 tslow "$O"
tb_has "one pass, slow test: by the faster" "::warning::trovato-kernel::a_test the test took 45.0 s"
expect "one pass, target: 45 and 46 s warn" 0 ttarget "$O"
tb_has "one pass, target: by twice the faster" "::warning::trovato-kernel::a_test took 90.0 s"
expect "one pass, drift: 45 and 46 s against a weight of 40 warn" 0 tb drift "$O"
tb_has "one pass, drift: by name" "::warning::trovato-kernel::a_test measured 90.0 s"
expect "one pass, slow test: 45 and 46 s fail in a change to the file" 1 changing $KT/a_test.rs -- tslow "$O"
expect "one pass, target: 45 and 46 s fail in a change to the file" 1 changing $KT/a_test.rs -- ttarget "$O"
mkone "$O" 500 61 62
expect "one pass, slow test: 61 and 62 s fail" 1 tslow "$O"
expect "one pass, target: 61 and 62 s fail" 1 ttarget "$O"
# The slower run keeps its own limit, as between two passes.
mkone "$O" 500 95 4
expect "one pass, slow test: 95 s once fails over three times the budget, 4 s again or not" 1 tslow "$O"
expect "one pass, target: 95 s once warns over the budget for both" 0 ttarget "$O"
tb_has "one pass, target: as its slower pass" "::warning::trovato-kernel::a_test took 95.0 s of test time in its slower pass alone"
mkone "$O" 500 125 4
expect "one pass, target: 125 s once fails at twice the budget for both" 1 ttarget "$O"
mkone "$O" 700 20
expect "one pass, shard: 700 s, 1400 s twice, warns" 0 tb shard "$O" 1
expect "one pass, shard: and nothing is named to run again for a warning" 0 tb over "$O" 1
if [ -s "$WORK/out" ]; then fail "one pass, shard: nothing"; else pass "one pass, shard: nothing"; fi
mkone "$O" 1001 20
expect "one pass, shard: 1001 s, 2002 s twice, fails" 1 tb shard "$O" 1
expect "one pass, shard: and every target is named to run again" 0 tb over "$O" 1
if [ "$(grep -c '^trovato-kernel::' "$WORK/out")" = 3 ]; then pass "one pass, shard: all three"; else fail "one pass, shard: all three"; fi
mkone "$O" 690 20
expect "one pass, shard: shard 4 is held to its own line" 0 tb shard "$O" 4
tb_has "one pass, shard: and is inside it" "inside the shard budget."
for gate in "tslow $O" "ttarget $O" "tb shard $O 1" "tb drift $O" "tb suite $O" "tb summary $O"; do
  for broken in "no mode, no second pass:rm $O/passes.txt" "a mode of two and no second pass:echo 2 > $O/passes.txt" \
    "a mode that is neither:echo one > $O/passes.txt" "a second pass there after all:cp $O/pass-1.txt $O/pass-2.txt" \
    "never settled what to run again:rm $O/again.list" "a target to run again that did not:echo trovato-kernel::b_test > $O/again.list" \
    "an empty first pass:: > $O/pass-1.txt; : > $O/pass-1.tests"; do
    mkone "$O" 500 20 19
    eval "${broken#*:}"
    # shellcheck disable=SC2086 # the gate and its arguments
    expect "one pass, ${gate%% "$O"*}: ${broken%%:*}, fails" 1 $gate
  done
done
mkone "$O" 500 20; rm "$O/passes.txt"
expect "one pass: over needs the mode said" 1 tb over "$O" 1
expect "one pass: fit takes no shard of one pass" 1 tb fit "$WORK/d/1" "$(mkone "$O" 500 20; echo "$O")"

# The suite: 60 s a shard over two passes, 240 in all, the ceiling 252.
mkonesuite() { mksuite "$@"; rm "$1/pass-2.txt" "$1/pass-2.time"; echo 1 > "$1/passes.txt"; : > "$1/again.list"; }
mkonesuite "$WORK/u/one1" 5 5
expect "one pass, suite: four shards at the baseline pass" 0 sb suite "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one1
tb_has "one pass, suite: each pass counted twice" "the suite: 240 s of normalized test time"
tb_has "one pass, suite: and it says so" "shard 4 ran one pass, counted twice"
mkonesuite "$WORK/u/one2" 5 5 new_test 7.5
expect "one pass, suite: 255 s is over the 252 s ceiling and warns" 0 sb suite "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one2
tb_has "one pass, suite: in as many words" "::warning::the suite's tests took 255 s of normalized test time"
expect "one pass, suite: as the same 255 s over two passes does" 0 sb suite "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/1 "$WORK"/u/new
mkonesuite "$WORK/u/one4" 5 5 new_test 30.5
expect "one pass, suite: 301 s is over the cap and fails" 1 sb suite "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one4
mkonesuite "$WORK/u/one3" 5 5 new_test 10
expect "one pass, suite: 260 s warns" 0 sb suite "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one3
echo trovato-kernel::new_test > "$WORK/u/one3/again.list"; echo "trovato-kernel::new_test 1" > "$WORK/u/one3/again.txt"; cp "$WORK/u/one3/again.txt" "$WORK/u/one3/again.tests"
expect "one pass, suite: a target that ran again counts both its runs" 0 sb suite "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one1 "$WORK"/u/one3
tb_has "one pass, suite: 10 and 1 s" "the suite: 251 s of normalized test time"
expect "one pass, summary: the table says which shards ran one" 0 sb summary "$WORK"/u/1 "$WORK"/u/one3
tb_has "one pass, summary: and what ran again" "- Shard 2 ran one pass, counted twice; run again and judged by the faster run: trovato-kernel::new_test"
}

run_again_cases() {
# What runs again: the shard script gets the targets over a budget, by name.
time_budget_fixtures
cat > "$WORK/shard-stub" <<'STUB'
#!/usr/bin/env bash
echo "ONLY=$ONLY"
for t in $ONLY; do
  echo "trovato-kernel::$t $AGAIN" >> "$TIMINGS_FILE"
  [ "$t" = "${EMPTY:-}" ] || echo "trovato-kernel::$t the test $AGAIN" >> "$TEST_TIMINGS_FILE"
done
[ -z "${PASS_TIME_FILE:-}" ] || echo "${AGAIN_TIME:-300}" > "$PASS_TIME_FILE"
exit "${STUB_EXIT:-0}"
STUB
chmod +x "$WORK/shard-stub"
rerun() { SHARD=1 SHARD_SCRIPT="$WORK/shard-stub" BUDGETS="$WORK/budgets.txt" ALLOW="$WORK/tallow.txt" WEIGHTS="$WORK/tweights.txt" "$ROOT/scripts/ci-rerun-over-budget.sh" "$O"; }
fresh() { mkone "$O" "$@"; rm "$O/again.list"; }
fresh 500 20; AGAIN=0 expect "run again: nothing over, nothing runs" 0 rerun
if grep -q ONLY= "$WORK/out" || [ -s "$O/again.list" ] || [ ! -f "$O/again.list" ]; then fail "run again: and that is written down"; else pass "run again: and that is written down"; fi
fresh 500 45; AGAIN=0 expect "run again: a target over its budget nobody changed, a warning, does not run" 0 rerun
if grep -q ONLY= "$WORK/out" || [ -s "$O/again.list" ] || [ ! -f "$O/again.list" ]; then fail "run again: and that is settled"; else pass "run again: and that is settled"; fi
export AGAIN=25
fresh 500 45; expect "run again: in a change to its file it does" 0 changing $KT/a_test.rs -- rerun
has "run again: that one alone" "$WORK/out" "ONLY=a_test "
fresh 500 65; expect "run again: a target over the line where it blocks runs" 0 rerun
has "run again: alone" "$WORK/out" "ONLY=a_test "
expect "run again: and its faster run passes the slow test budget" 0 tslow "$O"
expect "run again: and the target budget" 0 ttarget "$O"
export AGAIN=66
fresh 500 65; expect "run again: over a second time" 0 rerun
expect "run again: fails the slow test budget" 1 tslow "$O"
expect "run again: and the target budget" 1 ttarget "$O"
fresh 500 65; STUB_EXIT=1 expect "run again: a target that fails when it runs again fails" 1 rerun
expect "run again: and settles nothing, so the budgets fail too" 1 ttarget "$O"
export AGAIN=10
fresh 700 20; expect "run again: a shard over its own budget, a warning" 0 rerun
if grep -q ONLY= "$WORK/out"; then fail "run again: runs nothing"; else pass "run again: runs nothing"; fi
fresh 1010 20; expect "run again: a shard over its wall ceiling" 0 rerun
has "run again: runs every target" "$WORK/out" "ONLY=a_test b_test small_test "
# The second run of a whole shard is judged by the time it took: 400 s of it,
# with the same tests as the 1010 s one, is 1410 s; 1400 s is 2410 s.
fresh 1010 20; AGAIN_TIME=400 expect "run again: a shard over its wall ceiling once" 0 rerun
expect "run again: then under it with the faster run passes" 0 tb shard "$O" 1
tb_has "run again: by its own time" "pass 2: 400 s"
rm -f "$O/again.time"; expect "run again: a whole second run without its time fails" 1 tb shard "$O" 1
tb_has "run again: and names it" "again.time is missing or empty"
fresh 1010 20; AGAIN_TIME=1400 expect "run again: a shard over its wall ceiling twice" 0 rerun
expect "run again: fails it" 1 tb shard "$O" 1
tb_has "run again: with both runs' own times" "took 2410 s of wall time, over the 2000 s wall ceiling"
# Each gate alone asks for its target, by its own words.
alone() { # alone <gate> <target> <seconds>...: a target over that gate's budget only, one test per <seconds>
  local gate=$1 t=$2 s sum=0; shift 2
  fresh 500 20
  for f in txt tests; do grep -v "::$t " "$O/pass-1.$f" > "$O/next"; mv "$O/next" "$O/pass-1.$f"; done
  for s in "$@"; do sum=$((sum + s)); echo "trovato-kernel::$t test_$s $s" >> "$O/pass-1.tests"; done
  echo "trovato-kernel::$t $sum" >> "$O/pass-1.txt"
  : > "$O/again.list"
  for g in "slow:tslow $O" "target:ttarget $O"; do
    want=0; [ "${g%%:*}" != "$gate" ] || want=1
    # shellcheck disable=SC2086 # the gate and its arguments
    expect "run again, $gate alone: the ${g%%:*} budget ends $want" "$want" ${g#*:}
  done
  rm "$O/again.list"
  expect "run again, $gate alone: runs" 0 rerun
  has "run again, $gate alone: its target" "$WORK/out" "ONLY=$t "
}
alone slow big_test 61
alone target a_test 31 30
# Drift asks for nothing: it never fails.
fresh 500 20
for f in txt tests; do sed 's/^\(trovato-kernel::small_test .*\)1$/\17/' "$O/pass-1.$f" > "$O/next"; mv "$O/next" "$O/pass-1.$f"; done
expect "run again: a target off its weight" 0 rerun
if grep -q ONLY= "$WORK/out"; then fail "run again: runs nothing for the drift"; else pass "run again: runs nothing for the drift"; fi
expect "run again: which warns" 0 tb drift "$O"
tb_has "run again: by name" "::warning::trovato-kernel::small_test measured 14.0 s"
# An error that names no target of the shard is not dropped.
echo "nonsense" > "$WORK/bad-allow.txt"
fresh 500 20; expect "run again: a budget error about no target fails" 1 env SHARD=1 SHARD_SCRIPT="$WORK/shard-stub" BUDGETS="$WORK/budgets.txt" ALLOW="$WORK/bad-allow.txt" WEIGHTS="$WORK/tweights.txt" "$ROOT/scripts/ci-rerun-over-budget.sh" "$O"
tb_has "run again: and is shown" "malformed line in .config/slow-tests.txt"
fresh 1010 20; echo "trovato-kernel::empty_test 0.00" >> "$O/pass-1.txt"
expect "run again: a shard with a target of no tests" 0 env EMPTY=empty_test SHARD=1 SHARD_SCRIPT="$WORK/shard-stub" BUDGETS="$WORK/budgets.txt" ALLOW="$WORK/tallow.txt" WEIGHTS="$WORK/tweights.txt" "$ROOT/scripts/ci-rerun-over-budget.sh" "$O"
expect "run again: which no budget misses" 0 ttarget "$O"
unset AGAIN
fresh 500 20; rm "$O/pass-1.tests"; expect "run again: a missing first report fails" 1 rerun
fresh 500 20; rm "$O/passes.txt"; expect "run again: without the mode fails" 1 rerun

# How many passes: one only on the rule's own `false`.
cat > "$WORK/changed-stub" <<'STUB'
#!/usr/bin/env bash
[ -z "${GITHUB_OUTPUT:-}" ] || echo "second_pass=stub" >> "$GITHUB_OUTPUT"
# A shard asks for this answer alone: the others read the whole tree.
[ "$*" = "pull_request 7 second_pass" ] || exit 3
printf '%b' "$ANSWER"
exit "${STUB_EXIT:-0}"
STUB
chmod +x "$WORK/changed-stub"
passes() { # passes <name> <wanted> <event> <answer> [<exit>]
  : > "$WORK/passes.out"
  if ANSWER="$4" STUB_EXIT="${5:-0}" CI_CHANGED_JOBS="$WORK/changed-stub" GITHUB_OUTPUT="$WORK/passes.out" \
    "$ROOT/scripts/ci-test-passes.sh" "$3" 7 > "$WORK/out" 2>&1 && [ "$(cat "$WORK/passes.out")" = "passes=$2" ]; then
    pass "passes: $1"
  else
    fail "passes: $1"; sed 's/^/     /' "$WORK/out" "$WORK/passes.out"
  fi
}
passes "a change that needs one runs one" 1 pull_request 'coverage=true  (x)\nsecond_pass=false  (why)\n'
passes "a change that needs two runs two" 2 pull_request 'second_pass=true  (why)\n'
passes "a push runs two, whatever the rule would say" 2 push 'second_pass=false  (why)\n'
passes "a dispatched run runs two" 2 workflow_dispatch 'second_pass=false  (why)\n'
passes "no answer is two" 2 pull_request ''
passes "a failed answer is two" 2 pull_request 'second_pass=false  (why)\n' 2
passes "an answer that is neither is two" 2 pull_request 'second_pass=falsey  (why)\n'
passes "two answers are two" 2 pull_request 'second_pass=false  (why)\nsecond_pass=true  (why)\n'
}

workflow_cases() {
# A Test shard's passes compile nothing (B219), so no cache result may
# excuse its overrun: the shard records `true` itself and takes no other
# job's cache-hit.txt.
awk '/^  test:/ { on = 1; next } on && /^  [a-z]/ { exit } on' "$ROOT/.github/workflows/ci.yml" > "$WORK/test-job"
if grep -qE '^          echo true > target/ci-timings/cache-hit\.txt$' "$WORK/test-job" && [ "$(grep -c 'cache-hit' "$WORK/test-job")" -eq 1 ]; then
  pass "test job: an overrun fails whatever Build tests' cache restored"
else
  fail "test job: an overrun fails whatever Build tests' cache restored"; grep -n 'cache-hit' "$WORK/test-job" | sed 's/^/     /'
fi

# The Test time budgets job runs after failed shards too, for its summary;
# its gates wait for every shard to pass.
awk '/^  test-budgets:/ { on = 1; next } on && /^  [a-z]/ { exit } on' "$ROOT/.github/workflows/ci.yml" > "$WORK/budgets-job"
if grep -qE "^    if: .*needs\.test\.result" "$WORK/budgets-job"; then fail "budgets job: runs whatever the shards' result"; else pass "budgets job: runs whatever the shards' result"; fi
if [ "$(grep -cE "^        if: .*needs\.test\.result == 'success'" "$WORK/budgets-job")" -eq 2 ]; then pass "budgets job: drift and suite wait for green shards"; else fail "budgets job: drift and suite wait for green shards"; fi

# The last Admin accessibility job runs whatever became of its parts, a
# cancelled run included, and its own check is run here on each outcome: only
# modes, a kernel and parts that all succeeded pass, or a skip the `changes` job
# succeeded in saying, with a kernel that passed (B575cd).
a11y_verdict_always() {
  awk '
    /^  admin-a11y-all:/ { on = 1; next }
    on && /^  [a-z]/ { exit }
    on && /^    if: \$\{\{ always\(\) \}\}$/ { job = 1 }
    on && /^      - / { step = /- name: Every part passed$/ }
    on && step && /^        if: \$\{\{ always\(\) \}\}$/ { check = 1 }
    END { exit !(job && check) }' "$1"
}
expect "admin a11y: the last job runs on a cancelled run" 0 a11y_verdict_always "$ROOT/.github/workflows/ci.yml"
awk '/^  admin-a11y-all:/ { on = 1 } on && /^    if:/ { print "    if: ${{ !cancelled() }}"; on = 0; next } { print }' \
  "$ROOT/.github/workflows/ci.yml" > "$WORK/a11y-skipped.yml"
expect "admin a11y: a last job a cancelled run skips fails" 1 a11y_verdict_always "$WORK/a11y-skipped.yml"
awk '/^  admin-a11y-all:/ { on = 1; next } on && /^  [a-z]/ { exit }
  on && /^      - / { step = /- name: Every part passed$/; run = 0 }
  step && run { sub(/^          /, ""); print }
  step && /^        run: \|$/ { run = 1 }' "$ROOT/.github/workflows/ci.yml" > "$WORK/a11y-verdict.sh"
expect "admin a11y: the modes, the kernel and every part passed" 0 env RESULTS="success success success" bash -e "$WORK/a11y-verdict.sh"
for results in "success success failure" "success success cancelled" "success success skipped" "success failure skipped" "success cancelled skipped" "failure success skipped" "cancelled success skipped" "skipped success skipped" "success success " ""; do
  expect "admin a11y: '$results' fails" 1 env RESULTS="$results" bash -e "$WORK/a11y-verdict.sh"
done
a11y_verdict() { env CHANGES="$1" RULE="$2" RESULTS="$3" bash -e "$WORK/a11y-verdict.sh"; }
expect "admin a11y: a skip the changes job said passes" 0 a11y_verdict success none "skipped success skipped"
for results in "skipped failure skipped" "skipped cancelled skipped" "skipped skipped skipped" "success success success" "success success failure" "success success cancelled" "success success skipped" "failure success skipped" "cancelled success skipped" "skipped success failure" "skipped success success" ""; do
  expect "admin a11y: '$results' where a skip was said fails" 1 a11y_verdict success none "$results"
done
for changes in failure cancelled skipped ""; do
  expect "admin a11y: a skip from a changes job that is '$changes' fails" 1 a11y_verdict "$changes" none "skipped success skipped"
  expect "admin a11y: every part passing after a changes job that is '$changes' passes" 0 a11y_verdict "$changes" none "success success success"
done
for rule in all '["light","rtl"]' "" '"none"' "none none"; do
  expect "admin a11y: everything skipped on an answer of '$rule' fails" 1 a11y_verdict success "$rule" "skipped success skipped"
  expect "admin a11y: every part passing on an answer of '$rule' passes" 0 a11y_verdict success "$rule" "success success success"
done

# The Test and Coverage jobs split over the same shards (B619a), Coverage's with
# its offsets on top (above): the same shard list, and each job's one TOTAL_SHARDS line reads the count from its own
# matrix, so changing one list without the other, or setting a literal
# count, fails. Comments are not lines.
shard_parity() {
  awk '
    /^  [a-z][a-z-]*:$/ { job = $1; sub(/:$/, "", job); next }
    job != "test" && job != "coverage" { next }
    /^[ \t]*#/ { next }
    /^        shard: \[/ { list[job] = $0; lists[job]++ }
    /^[ \t]*TOTAL_SHARDS:/ {
      if ($0 == "      TOTAL_SHARDS: ${{ strategy.job-total }}") good[job]++; else bad[job]++
    }
    END {
      ok = 1
      for (i = 1; i <= 2; i++) {
        j = (i == 1) ? "test" : "coverage"
        if (lists[j] != 1) { print j ": " lists[j] + 0 " shard lists"; ok = 0 }
        if (good[j] != 1 || bad[j] > 0) { print j ": TOTAL_SHARDS is not its matrix count alone"; ok = 0 }
      }
      if (list["test"] != list["coverage"]) { print "the shard lists differ"; ok = 0 }
      exit !ok
    }' "$1"
}
expect "shards: the workflow as committed passes" 0 shard_parity "$ROOT/.github/workflows/ci.yml"
awk '/^  coverage:/ { c = 1 } /^  [a-z][a-z-]*:$/ && !/^  coverage:/ { c = 0 }
  c && /^        shard: \[/ { print "        shard: [1, 2, 3, 4]"; next } { print }' "$ROOT/.github/workflows/ci.yml" > "$WORK/shards-list.yml"
expect "shards: a Coverage list unlike the Test list fails" 1 shard_parity "$WORK/shards-list.yml"
awk '/^  coverage:/ { c = 1 } /^  [a-z][a-z-]*:$/ && !/^  coverage:/ { c = 0 }
  c && /^      TOTAL_SHARDS:/ { print "      # TOTAL_SHARDS: ${{ strategy.job-total }}"; print "      TOTAL_SHARDS: 6"; next } { print }' "$ROOT/.github/workflows/ci.yml" > "$WORK/shards-literal.yml"
expect "shards: a literal Coverage count beside a commented-out one fails" 1 shard_parity "$WORK/shards-literal.yml"
awk '/^  coverage:/ { c = 1 } /^  [a-z][a-z-]*:$/ && !/^  coverage:/ { c = 0 }
  c && /^      TOTAL_SHARDS:/ { next }
  /^      TOTAL_SHARDS: \$\{\{ strategy.job-total \}\}$/ && !c { print; print; next } { print }' "$ROOT/.github/workflows/ci.yml" > "$WORK/shards-twice.yml"
expect "shards: two count lines in Test and none in Coverage fail" 1 shard_parity "$WORK/shards-twice.yml"


# ── ci.yml's concurrency (B575ar) ────────────────────────────────────────────
# A pull request's new push cancels its older CI run. Pushes to `main` share
# one group and cancel nothing (B575bv): one run goes, the newest waits, and
# GitHub drops the waiting one in between. Every other event's run, a dispatch
# or the nightly one, has a group of its own, so it is never cancelled and
# never waits. No other
# workflow may name the prefix, in any case (GitHub compares groups without
# it), and a workflow ci.yml calls may have no `concurrency` at all: a group
# shared between them would make runs wait for, or drop, each other.
ci_concurrency() { # <workflows directory>
  local ok=0 want got f
  want="concurrency:
  group: ci-run-\${{ github.event_name == 'pull_request' && github.event.pull_request.number || github.event_name == 'push' && 'main' || github.run_id }}
  cancel-in-progress: \${{ github.event_name == 'pull_request' }}"
  got=$(awk '/^concurrency:/ { on = 1; print; next } /^[^ ]/ { on = 0 } on && NF && !/^ *#/' "$1/ci.yml")
  if [ "$got" != "$want" ]; then echo "ci.yml's concurrency block is not the expected one: $got"; ok=1; fi
  if grep -nE '^ +concurrency:' "$1/ci.yml"; then echo "a job of ci.yml has a concurrency block"; ok=1; fi
  for f in "$1"/*.yml "$1"/*.yaml; do
    [ -e "$f" ] && [ "$f" != "$1/ci.yml" ] || continue
    if grep -iHnE '^[^#]*ci-run-' "$f"; then echo "a group shares ci.yml's prefix"; ok=1; fi
  done
  for f in $(sed -n 's|^    uses: \./\.github/workflows/||p' "$1/ci.yml"); do
    if grep -HnE '^ *concurrency:' "$1/$f"; then echo "ci.yml calls $f, which has a concurrency block"; ok=1; fi
  done
  return "$ok"
}
# ci_concurrency_edit <name> <file> <sed expression>: the edited copy fails.
ci_concurrency_edit() {
  rm -rf "$WORK/cc"
  cp -R "$ROOT/.github/workflows" "$WORK/cc"
  sed "$3" "$ROOT/.github/workflows/$2" > "$WORK/cc/$2"
  if cmp -s "$ROOT/.github/workflows/$2" "$WORK/cc/$2"; then fail "concurrency: $1: the edit changed nothing"; return; fi
  expect "concurrency: $1" 1 ci_concurrency "$WORK/cc"
}
expect "concurrency: the workflows as committed pass" 0 ci_concurrency "$ROOT/.github/workflows"
ci_concurrency_edit "a group shared by ref fails" ci.yml 's/|| github.run_id }}/|| github.ref }}/'
ci_concurrency_edit "a push to main with a group of its own fails" ci.yml "s/ || github.event_name == 'push' && 'main'//"
ci_concurrency_edit "dispatched and nightly runs in main's group fail" ci.yml "s/ && 'main' || github.run_id }}/ \&\& 'main' || 'main' }}/"
ci_concurrency_edit "a pull request in main's group fails" ci.yml "s/group: ci-run-.*/group: ci-run-main/"
ci_concurrency_edit "cancelling main's running run fails" ci.yml "s/^  cancel-in-progress: .*/  cancel-in-progress: \${{ github.event_name != 'schedule' }}/"
ci_concurrency_edit "cancelling every event fails" ci.yml 's/^  cancel-in-progress: .*/  cancel-in-progress: true/'
ci_concurrency_edit "no block fails" ci.yml '/^concurrency:/d'
ci_concurrency_edit "another workflow with the prefix fails" flake-gate.yml 's/^  group: flake-gate-/  group: ci-run-/'
ci_concurrency_edit "the prefix in capitals fails" flake-gate.yml 's/^  group: flake-gate-/  group: CI-RUN-/'
ci_concurrency_edit "the prefix in an inline mapping fails" refresh-weights.yml 's/^concurrency: .*/concurrency: { group: ci-run-752 }/'
ci_concurrency_edit "a called workflow with a block fails" lean.yml 's/^jobs:/concurrency: lean\
&/'

# ── the jobs a pull request may skip (B575bv) ────────────────────────────────
# Coverage, the theme and the administration's checks, the two cluster jobs and
# the Pagefind Harness, and no other job, read the `changes` job's answers; each skips only on the `false` of a `changes` job
# that succeeded, and the job that tests the cluster never does; the release build
# (Build) reads none and never runs on a pull request (B575cf);
# that job runs on a pull request alone; and the theme checks' last job reports
# through scripts/ci-theme-a11y-result.sh.
#
# split_jobs <ci.yml>: each job's lines, without its comments, in a file of its
# own under $WORK/jobs, and their names, in order, in $WORK/jobs.list. One read
# of the workflow for each edit of it, not one for each question about a job
# (B575ca).
split_jobs() {
  rm -rf "$WORK/jobs"; mkdir "$WORK/jobs"
  awk -v dir="$WORK/jobs/" '
    /^  [A-Za-z0-9_-]+:$/ {
      if (out != "") close(out)
      name = substr($0, 3, length($0) - 3); out = ""
      if (!(name in seen)) { seen[name] = 1; print name; out = dir name; printf "" > out }
      next
    }
    out != "" && !/^ *#/ { print > out }' "$1" > "$WORK/jobs.list"
}
# job_has <job> <grep options>: whether the job is there and its lines match.
job_has() { local file="$WORK/jobs/$1"; shift; [ -f "$file" ] && grep -q "$@" "$file"; }
skip_wiring() { # skip_wiring <ci.yml>
  local ok=0 readers
  split_jobs "$1"
  # The file names in the workflow's order, which is the order grep lists them in.
  readers=$(cd "$WORK/jobs" && xargs grep -lE 'needs\.changes|^    needs:.*[^a-z-]changes([^a-z-]|$)|^      - changes$' < "$WORK/jobs.list" | tr '\n' ' ')
  if [ "$readers" != "coverage pagefind-harness admin-a11y-modes admin-a11y-all theme-a11y-themes theme-a11y-all cluster cluster-image " ]; then echo "these jobs read the changes job: $readers"; ok=1; fi
  if ! job_has changes -xF "    if: github.event_name == 'pull_request'"; then echo "changes' if: is not the expected one"; ok=1; fi
  if ! job_has coverage -xF "    if: \${{ !cancelled() && github.event_name != 'schedule' && (needs.changes.result != 'success' || needs.changes.outputs.coverage != 'false') }}"; then echo "coverage's if: is not the expected one"; ok=1; fi
  if ! job_has theme-a11y-themes -xF "    if: \${{ !cancelled() && (needs.changes.result != 'success' || needs.changes.outputs.themes != 'none') }}"; then echo "theme-a11y-themes' if: is not the expected one"; ok=1; fi
  if ! job_has theme-a11y-all -F 'ci-theme-a11y-result.sh "$RULE" "$CHANGES" "$THEMES" "$KERNEL" "$PARTS" "$CHECKED"'; then echo "theme-a11y-all does not run ci-theme-a11y-result.sh"; ok=1; fi
  if ! job_has theme-a11y-themes -F './scripts/ci-theme-a11y-themes.sh "$RULE" "$CHANGES" | tee -a "$GITHUB_OUTPUT"'; then echo "theme-a11y-themes does not run ci-theme-a11y-themes.sh"; ok=1; fi
  if ! job_has admin-a11y-modes -xF "    if: \${{ !cancelled() && (needs.changes.result != 'success' || needs.changes.outputs.admin_modes != 'none') }}"; then echo "admin-a11y-modes' if: is not the expected one"; ok=1; fi
  if ! job_has admin-a11y-modes -F './scripts/ci-admin-a11y-modes.sh "$RULE" "$CHANGES" | tee -a "$GITHUB_OUTPUT"'; then echo "admin-a11y-modes does not run ci-admin-a11y-modes.sh"; ok=1; fi
  if ! job_has admin-a11y -xF '      MODES: ${{ needs.admin-a11y-modes.outputs.modes }}'; then echo "the administration's parts are not told the modes"; ok=1; fi
  if ! job_has admin-a11y -xF "    if: \${{ !cancelled() && needs.admin-a11y-modes.result == 'success' && needs.a11y-kernel.result == 'success' }}"; then echo "admin-a11y's if: is not the expected one"; ok=1; fi
  # In the step that gives the verdict and in the one that works the modes out.
  local input
  for input in 'RULE: ${{ needs.changes.outputs.admin_modes }}' 'CHANGES: ${{ needs.changes.result }}'; do
    if [ "$(grep -cxF "          $input" "$WORK/jobs/admin-a11y-all")" != 2 ]; then echo "a step of admin-a11y-all is not told the answer: $input"; ok=1; fi
  done
  if [ "$(grep -cxF "        if: \${{ !cancelled() && needs.a11y-kernel.result == 'success' && steps.modes.outputs.skip != 'true' }}" "$WORK/jobs/admin-a11y-all")" != 3 ]; then echo "admin-a11y-all counts tests on a skip, or not otherwise"; ok=1; fi
  if ! job_has admin-a11y-all -F './scripts/ci-admin-a11y-result.sh "$RULE" "$CHANGES" "$CHECKED"'; then echo "admin-a11y-all does not run ci-admin-a11y-result.sh"; ok=1; fi
  if ! job_has admin-a11y-all -xF '          MODES: ${{ steps.modes.outputs.modes }}'; then echo "admin-a11y-all does not hold the reports to the modes it worked out itself"; ok=1; fi
  # The Test shards' passes: the condition of each step in the chain. What
  # lets one run without the second pass is the rule's 1 and the step in the
  # second pass's place, never a second pass that was merely skipped.
  local step want one="(steps.passes.outputs.passes == '1' && steps.again.outcome == 'success')"
  while IFS='|' read -r step want; do
    if [ "$(awk -v s="$step" '
      $0 == "        id: " s || index($0, "      - name: " s) == 1 { on = 1 }
      on && /^        if: / { sub(/^        if: /, ""); print; exit }' "$WORK/jobs/test")" != "\${{ !cancelled() && $want }}" ]; then
      echo "the Test job's step $step has not the expected condition"; ok=1
    fi
  done <<EOF
snapshot|steps.pass1.outcome == 'success' && steps.passes.outputs.passes != '1'
pass2|steps.snapshot.outcome == 'success'
again|steps.pass1.outcome == 'success' && steps.passes.outputs.passes == '1'
grow|steps.pass2.outcome == 'success'
guard|(steps.grow.outcome == 'success' || $one)
Slow test budget|steps.guard.outcome == 'success'
Target time budget|(steps.pass2.outcome == 'success' || $one)
Shard time budget|(steps.pass2.outcome == 'success' || $one)
EOF
  if ! job_has test -xF '          echo "${PASSES:-2}" > target/ci-timings/passes.txt'; then echo "the Test job does not write its passes down, two unless told one"; ok=1; fi
  if ! job_has cluster-image -xF "    if: \${{ !cancelled() && github.event_name != 'schedule' && (needs.changes.result != 'success' || needs.changes.outputs.release_image != 'false') }}"; then echo "cluster-image's if: is not the expected one"; ok=1; fi
  if ! job_has pagefind-harness -xF "    if: \${{ !cancelled() && github.event_name != 'schedule' && (needs.changes.result != 'success' || needs.changes.outputs.harness != 'false') }}"; then echo "pagefind-harness' if: is not the expected one"; ok=1; fi
  if ! job_has pagefind-harness -xF "    needs: changes"; then echo "pagefind-harness does not wait for the changes job"; ok=1; fi
  if ! job_has changes -xF '      harness: ${{ steps.decide.outputs.harness }}'; then echo "the changes job does not hand on the harness's answer"; ok=1; fi
  # The release build reads no answer: every event but the nightly run and a pull request.
  if ! job_has build -xF "    if: github.event_name != 'schedule' && github.event_name != 'pull_request'"; then echo "build's if: is not the expected one"; ok=1; fi
  if ! job_has cluster -xF "    if: \${{ !cancelled() && github.event_name != 'schedule' }}"; then echo "cluster's if: is not the expected one"; ok=1; fi
  if ! job_has cluster -F 'ci-cluster-source.sh "$EVENT" "$CHANGES" "$WANTED" "$IMAGE" "$KERNEL" "$TESTS"'; then echo "cluster does not run ci-cluster-source.sh"; ok=1; fi
  return "$ok"
}
skip_wiring_edit() { # skip_wiring_edit <name> <sed expression>: the edited copy fails
  sed "$2" "$ROOT/.github/workflows/ci.yml" > "$WORK/skip.yml"
  if cmp -s "$ROOT/.github/workflows/ci.yml" "$WORK/skip.yml"; then fail "skip: $1: the edit changed nothing"; return; fi
  expect "skip: $1" 1 skip_wiring "$WORK/skip.yml"
}
expect "skip: the workflow as committed passes" 0 skip_wiring "$ROOT/.github/workflows/ci.yml"
skip_wiring_edit "coverage skipped on what a failed changes job had written fails" "s/(needs.changes.result != 'success' || needs.changes.outputs.coverage != 'false')/needs.changes.outputs.coverage != 'false'/"
skip_wiring_edit "the theme checks skipped on what a failed changes job had written fail" "s/(needs.changes.result != 'success' || needs.changes.outputs.themes != 'none')/needs.changes.outputs.themes != 'none'/"
skip_wiring_edit "the release image skipped on what a failed changes job had written fails" "s/(needs.changes.result != 'success' || needs.changes.outputs.release_image != 'false')/needs.changes.outputs.release_image != 'false'/"
skip_wiring_edit "the harness skipped on what a failed changes job had written fails" "s/(needs.changes.result != 'success' || needs.changes.outputs.harness != 'false')/needs.changes.outputs.harness != 'false'/"
skip_wiring_edit "the harness skipped when the changes job failed or never ran fails" "/^  pagefind-harness:\$/,/^  editor:\$/s/needs.changes.result != 'success' || /needs.changes.result == 'success' \&\& /"
skip_wiring_edit "the harness skipped with a changes job that failed, for want of !cancelled(), fails" "/^  pagefind-harness:\$/,/^  editor:\$/s/!cancelled() \&\& //"
skip_wiring_edit "a harness that does not wait for the answer fails" "/^  pagefind-harness:\$/,/^  editor:\$/{/^    needs: changes\$/d;}"
skip_wiring_edit "an answer on the harness that is not handed on fails" '/^      harness: /d'
skip_wiring_edit "a release build on pull requests fails" "/^  build:\$/,/^  doc:\$/s/ \&\& github.event_name != 'pull_request'//"
skip_wiring_edit "a release build on pushes alone fails" "/^  build:\$/,/^  doc:\$/s/if: .*/if: github.event_name == 'push'/"
skip_wiring_edit "a Cluster job that is skipped with its image fails" "/^  cluster:\$/,/^  cluster-image:\$/s/if: .*schedule.*/if: needs.cluster-image.result == 'success'/"
skip_wiring_edit "a Cluster job that does not check the results fails" 's/ci-cluster-source.sh/true/'
skip_wiring_edit "a changes job that also runs on main fails" "/^  changes:\$/,/^  fmt:\$/s/if: github.event_name == 'pull_request'/if: github.event_name != 'schedule'/"
skip_wiring_edit "the administration's kernel waiting for the changes job fails" 's/^    name: Accessibility kernel$/&\
    needs: changes/'
skip_wiring_edit "the administration's modes skipped when the changes job is fail" "/^  admin-a11y-modes:\$/,/^  admin-a11y:\$/s/if: .*/if: needs.changes.result == 'success'/"
skip_wiring_edit "the administration's checks skipped on what a failed changes job had written fail" "s/(needs.changes.result != 'success' || needs.changes.outputs.admin_modes != 'none')/needs.changes.outputs.admin_modes != 'none'/"
skip_wiring_edit "the administration's parts starting when their kernel failed fail" "/^  admin-a11y:\$/,/^  admin-a11y-all:\$/s/ && needs.a11y-kernel.result == 'success'//"
for input in RULE CHANGES; do
  skip_wiring_edit "a verdict on the administration that is not told $input fails" "/^      - name: Every part passed\$/,/^        run:/{/^          $input: /d;}"
  skip_wiring_edit "a last job whose modes step is not told $input fails" "/^        id: modes\$/,/^        run:/{/^          $input: /d;}"
done
skip_wiring_edit "a last job that leaves the count of the tests out for another reason fails" "s/steps.modes.outputs.skip != 'true'/steps.modes.outputs.skip == 'false'/"
skip_wiring_edit "parts of the administration that are not told the modes fail" '/^      MODES: /d'
skip_wiring_edit "a last job that takes the administration's modes from the parts' job fails" 's/steps.modes.outputs.modes/needs.admin-a11y-modes.outputs.modes/'
skip_wiring_edit "a last job that does not work the administration's modes out fails" 's/ci-admin-a11y-result.sh/true/'
skip_wiring_edit "the Test shards waiting for the changes job fails" 's/^  test:$/&\
    needs: [changes]/'
skip_wiring_edit "budgets that run after a second pass skipped for any reason fail" "s/steps.pass2.outcome == 'success' || (steps.passes.outputs.passes == '1' \&\& steps.again.outcome == 'success')/steps.pass2.outcome != 'failure'/"
skip_wiring_edit "a guard that runs without either fails" "s/(steps.grow.outcome == 'success' || (steps.passes.outputs.passes == '1' \&\& steps.again.outcome == 'success'))/steps.pass1.outcome == 'success'/"
skip_wiring_edit "a second pass skipped when the shard has no answer fails" "s/steps.passes.outputs.passes != '1'/steps.passes.outputs.passes == '2'/"
skip_wiring_edit "a shard that is one pass unless told two fails" 's/PASSES:-2/PASSES:-1/'
skip_wiring_edit "a last job that does not check the results fails" 's/ci-theme-a11y-result.sh/true/'

# The modes of the administration's checks, and the last job's own word on them
# (B575ce): the answer of a changes job that succeeded, or every mode.
MODES4='["light","dark","narrow","rtl"]' PAIR='["light","rtl"]'
admin_modes() { # admin_modes <name> <modes> <left> <count> <parts> <rule> <changes>
  if [ "$("$ROOT/scripts/ci-admin-a11y-modes.sh" "$6" "$7" 2> /dev/null)" = "modes=$2
left=$3
count=$4
parts=$5" ]; then pass "admin modes: $1"; else fail "admin modes: $1"; fi
}
admin_modes "a list is those modes in two parts, and the rest are left" "$PAIR" '["dark","narrow"]' 2 '[1,2]' "$PAIR" success
admin_modes "in the order of the checks, each once" "$PAIR" '["dark","narrow"]' 2 '[1,2]' '["rtl","light","light"]' success
admin_modes "three modes take two parts" '["light","dark","rtl"]' '["narrow"]' 2 '[1,2]' '["light","dark","rtl"]' success
admin_modes "all is every mode in two parts" "$MODES4" '[]' 2 '[1,2]' all success
admin_modes "a list from a changes job that failed is every mode" "$MODES4" '[]' 2 '[1,2]' "$PAIR" failure
admin_modes "a list from a changes job that was cancelled is every mode" "$MODES4" '[]' 2 '[1,2]' "$PAIR" cancelled
admin_modes "no changes job, as on main, is every mode" "$MODES4" '[]' 2 '[1,2]' "" skipped
for odd in "" none true light '[]' '{}' '"light"' '["light"' '["light",1]' '["light","sepia"]' '["light","webkit"]' '["light"] ["narrow"]' '["light"] junk' '["light"]' '["rtl"]' '["light","narrow"]' '["dark","narrow","rtl"]'; do
  admin_modes "an answer of '$odd' is every mode" "$MODES4" '[]' 2 '[1,2]' "$odd" success
done

# A checkout whose rule names no standing modes leaves none out.
mkdir -p "$WORK/no-pair/scripts" "$WORK/no-pair/tests/admin-a11y" "$WORK/no-pair/crates/ci-tools/src"
cp "$ROOT/scripts/ci-admin-a11y-modes.sh" "$WORK/no-pair/scripts/"
cp "$ROOT/tests/admin-a11y/package.json" "$WORK/no-pair/tests/admin-a11y/"
: > "$WORK/no-pair/crates/ci-tools/src/changed_jobs.rs"
expect "admin modes: a rule with no standing modes answers" 0 "$WORK/no-pair/scripts/ci-admin-a11y-modes.sh" "$PAIR" success
has "admin modes: and it is every mode" "$WORK/out" "modes=$MODES4"

# admin_result <RULE> <CHANGES> <CHECKED>
admin_result() { : > "$WORK/admin.md"; : > "$WORK/admin.out"; GITHUB_OUTPUT="$WORK/admin.out" GITHUB_STEP_SUMMARY="$WORK/admin.md" "$ROOT/scripts/ci-admin-a11y-result.sh" "$@"; }
expect "admin result: the modes of the answer pass" 0 admin_result "$PAIR" success "$PAIR"
has "admin result: and the job summary names them and the rest" "$WORK/admin.md" 'Modes to check: light, rtl. Left to `main`, which checks every mode: dark, narrow.'
has "admin result: and what to say once their tests are counted" "$WORK/admin.out" "checked=The administration was checked in these modes, and passed: light, rtl."
if grep -q "was checked" "$WORK/admin.md"; then fail "admin result: and claims no check that has not been counted"; else pass "admin result: and claims no check that has not been counted"; fi
has "admin result: and the reports are held to them" "$WORK/admin.out" "modes=$PAIR"
expect "admin result: every mode passes" 0 admin_result all success "$MODES4"
has "admin result: and the job summary says every mode" "$WORK/admin.md" "Modes to check: light, dark, narrow, rtl, which is every mode."
# The claim that the modes were checked is the last job's last step, with no
# condition of its own, so it runs only when the parts passed and their reports
# were counted.
last_step() { # last_step <ci.yml>
  split_jobs "$1"
  awk '/^      - / { step = "" } { step = step $0 "\n" } END { printf "%s", step }' "$WORK/jobs/admin-a11y-all" > "$WORK/last-step"
  grep -qxF '          LINE: ${{ steps.modes.outputs.checked }}' "$WORK/last-step" && ! grep -q '^        if:' "$WORK/last-step"
}
expect "admin a11y: the modes are said to be checked last, and only then" 0 last_step "$ROOT/.github/workflows/ci.yml"
sed 's/^      - name: Say which modes were checked$/&\
        if: ${{ !cancelled() }}/' "$ROOT/.github/workflows/ci.yml" > "$WORK/said.yml"
expect "admin a11y: saying so after a failed part fails" 1 last_step "$WORK/said.yml"
# A skip: nothing is counted, and the last step says why.
expect "admin result: a skip passes" 0 admin_result none success ""
has "admin result: and the tests are not counted" "$WORK/admin.out" "skip=true"
has "admin result: and the last step says why nothing was checked" "$WORK/admin.out" 'checked=The administration'"'"'s checks did not run: every file this pull request changes is on the list of paths that cannot change the administration (the job Which checks this change needs). They run in full on `main`.'
expect "admin result: a skip with parts that were given modes fails" 1 admin_result none success "$PAIR"
if [ -s "$WORK/admin.out" ]; then fail "admin result: and says no skip"; else pass "admin result: and says no skip"; fi
for changes in failure cancelled skipped; do
  expect "admin result: a skip from a changes job that is $changes fails" 1 admin_result none "$changes" ""
  expect "admin result: every mode on a skip from a changes job that is $changes passes" 0 admin_result none "$changes" "$MODES4"
  if grep -q "^skip=" "$WORK/admin.out"; then fail "admin result: and its tests are counted"; else pass "admin result: and its tests are counted"; fi
done
expect "admin result: every mode on main passes" 0 admin_result "" skipped "$MODES4"
expect "admin result: every mode after a failed changes job passes" 0 admin_result "$PAIR" failure "$MODES4"
expect "admin result: two modes after a failed changes job fail" 1 admin_result "$PAIR" failure "$PAIR"
expect "admin result: two modes where every mode was wanted fail" 1 admin_result all success "$PAIR"
has "admin result: and the reports are held to every mode" "$WORK/admin.out" "modes=$MODES4"
if [ -s "$WORK/admin.md" ]; then fail "admin result: and the job summary claims nothing"; else pass "admin result: and the job summary claims nothing"; fi
expect "admin result: two modes on an unknown mode fail" 1 admin_result '["light","sepia"]' success "$PAIR"
expect "admin result: one mode of the two fails" 1 admin_result "$PAIR" success '["light"]'
expect "admin result: every mode where two were wanted fails" 1 admin_result "$PAIR" success "$MODES4"
expect "admin result: no modes named fail" 1 admin_result "$PAIR" success ""

# A checkout of four themes, one with a name that would write to a log.
for t in cronaca foglio pietra trovato_rs; do mkdir -p "$WORK/repo/themes/$t"; : > "$WORK/repo/themes/$t/theme.toml"; done
mkdir -p "$WORK/repo/themes/not-a-theme"
ALL4='["cronaca","foglio","pietra","trovato_rs"]' TWO='["pietra","trovato_rs"]'
theme_list() { # theme_list <name> <wanted themes> <wanted left> <rule> <changes>
  if [ "$("$ROOT/scripts/ci-theme-a11y-themes.sh" "$4" "$5" "$WORK/repo" 2> /dev/null)" = "themes=$2
left=$3" ]; then pass "themes: $1"; else fail "themes: $1"; fi
}
theme_list "a list is those themes, and the rest are left" "$TWO" '["cronaca","foglio"]' "$TWO" success
theme_list "in the order of their names, each once" "$TWO" '["cronaca","foglio"]' '["trovato_rs","pietra","pietra"]' success
theme_list "all is every theme" "$ALL4" '[]' all success
theme_list "a list from a changes job that failed is every theme" "$ALL4" '[]' "$TWO" failure
theme_list "no changes job, as on main, is every theme" "$ALL4" '[]' "" skipped
for odd in "" none true pietra '[]' '{}' '"pietra"' '["pietra"' '["pietra",1]' '["pietra","gone"]' '["not-a-theme"]' '["pietra"] ["foglio"]' 'null ["pietra"]' '["pietra"] 1' '["pietra"] junk' '["../themes/pietra"]'; do
  theme_list "an answer of '$odd' is every theme" "$ALL4" '[]' "$odd" success
done
mkdir -p "$WORK/none"
expect "themes: a checkout with none fails" 1 "$ROOT/scripts/ci-theme-a11y-themes.sh" all success "$WORK/none"

# theme_result <RULE> <CHANGES> <THEMES> <KERNEL> <PARTS> <CHECKED>
theme_result() { : > "$WORK/theme.md"; THEMES_ROOT="$WORK/repo" GITHUB_STEP_SUMMARY="$WORK/theme.md" "$ROOT/scripts/ci-theme-a11y-result.sh" "$@"; }
expect "theme result: skipped by the rule passes" 0 theme_result none success skipped success skipped ""
if grep -q "The theme checks did not run" "$WORK/theme.md"; then pass "theme result: and the job summary says so"; else fail "theme result: and the job summary says so"; fi
expect "theme result: a kernel the administration's checks answer for does not fail the skip" 0 theme_result none success skipped failure skipped ""
expect "theme result: every part of the chosen themes passing passes" 0 theme_result "$TWO" success success success success "$TWO"
has "theme result: and the job summary names them and the rest" "$WORK/theme.md" 'Themes checked: pietra, trovato_rs. Left to `main`, which checks every theme: cronaca, foglio.'
expect "theme result: every theme passing passes" 0 theme_result all success success success success "$ALL4"
has "theme result: and the job summary says every theme" "$WORK/theme.md" "Every theme was checked: cronaca, foglio, pietra, trovato_rs."
expect "theme result: fewer themes than were chosen fail" 1 theme_result "$TWO" success success success success '["pietra"]'
expect "theme result: the chosen themes where every theme was wanted fail" 1 theme_result all success success success success "$TWO"
expect "theme result: the chosen themes on an answer nobody can read fail" 1 theme_result '["gone"]' success success success success "$TWO"
expect "theme result: no themes named fail" 1 theme_result "$TWO" success success success success ""
expect "theme result: the changes job failing with every theme passing passes" 0 theme_result "" failure success success success "$ALL4"
expect "theme result: a changes job that wrote a list and then failed leaves out no theme" 1 theme_result "$TWO" failure success success success "$TWO"
expect "theme result: a changes job that said skip and then failed, with every theme passing, passes" 0 theme_result none failure success success success "$ALL4"
expect "theme result: every theme passing with the changes job skipped, as on main, passes" 0 theme_result "" skipped success success success "$ALL4"
expect "theme result: a part failing fails" 1 theme_result "$TWO" success success success failure "$TWO"
expect "theme result: a part cancelled fails" 1 theme_result "$TWO" success success success cancelled "$TWO"
expect "theme result: the parts skipped because the kernel failed fail" 1 theme_result "$TWO" success success failure skipped "$TWO"
expect "theme result: the parts skipped because the themes job failed fail" 1 theme_result "$TWO" success failure success skipped ""
expect "theme result: everything skipped with no answer fails" 1 theme_result "" failure skipped success skipped ""
expect "theme result: everything skipped against the answer fails" 1 theme_result "$TWO" success skipped success skipped ""
expect "theme result: a skip the changes job did not finish saying fails" 1 theme_result none failure skipped success skipped ""
expect "theme result: a part that ran and failed under a skip fails" 1 theme_result none success success success failure "$TWO"
expect "theme result: a missing result fails" 1 theme_result none success skipped
mkdir -p "$WORK/repo/themes/x::error::[y]"; : > "$WORK/repo/themes/x::error::[y]/theme.toml"
expect "theme result: a theme whose name is not a plain one" 0 theme_result all success success success success '["cronaca","foglio","pietra","trovato_rs","x::error::[y]"]'
has "theme result: is not printed as it came" "$WORK/theme.md" "Every theme was checked: cronaca, foglio, pietra, trovato_rs, x??error???y?."

# RELEASING.md's look for a green run of the commit to tag: its own filter, run
# on a list, counts a push's or a dispatched run and never the nightly one,
# which runs no Test shard.
release_filter=$(sed -n "s/^  --jq '\(.*\)'\$/\1/p" "$ROOT/docs/RELEASING.md")
echo '[{"databaseId":1,"event":"schedule","status":"completed","conclusion":"success"},{"databaseId":2,"event":"push","status":"completed","conclusion":"cancelled"},{"databaseId":3,"event":"workflow_dispatch","status":"completed","conclusion":"success"}]' |
  jq -r "$release_filter" > "$WORK/release-runs"
has "release: a dispatched run of the commit is listed" "$WORK/release-runs" "3 workflow_dispatch completed success"
has "release: a dropped run is listed as cancelled" "$WORK/release-runs" "2 push completed cancelled"
if grep -q schedule "$WORK/release-runs"; then fail "release: the nightly run is not listed"; else pass "release: the nightly run is not listed"; fi

# ── ci-check-plugin-build-parity.sh ──────────────────────────────────────────

parity() { "$ROOT/scripts/ci-check-plugin-build-parity.sh" "$1"; }
expect "parity: the workflow as committed passes" 0 parity "$ROOT/.github/workflows/ci.yml"
# Coverage building its own list again, the B235 shape.
awk '
  /^  coverage:/ { inc = 1 }
  inc && /run: \.\/scripts\/ci-build-plugins\.sh/ {
    print "        run: |"
    print "          cargo build -p trovato_blog \\"
    print "            --target wasm32-wasip1 --release"
    print "          cp target/wasm32-wasip1/release/trovato_blog.wasm plugins/trovato_blog/"
    inc = 0; next
  }
  { print }' "$ROOT/.github/workflows/ci.yml" > "$WORK/own-list.yml"
expect "parity: a Coverage job with its own list fails" 1 parity "$WORK/own-list.yml"
if grep -q "job 'coverage' does not build" "$WORK/out" && grep -q "keeps its own list" "$WORK/out"; then
  pass "parity: it names the job and the hand-kept list"
else
  fail "parity: it names the job and the hand-kept list"; sed 's/^/     /' "$WORK/out"
fi
# A Build tests job that does not call the script at all.
awk '/^  build-tests:/ { inc = 1 } /^  unit-tests:/ { inc = 0 }
  inc && /run: \.\/scripts\/ci-build-plugins\.sh/ { print "        run: echo no plugins"; next }
  { print }' "$ROOT/.github/workflows/ci.yml" > "$WORK/no-call.yml"
expect "parity: a Build tests job that skips the script fails" 1 parity "$WORK/no-call.yml"
# Coverage's call made conditional: the step would be skipped on the pushes to
# main, where Coverage mostly runs.
awk '/^  coverage:/ { inc = 1 }
  inc && /run: \.\/scripts\/ci-build-plugins\.sh/ { print "        if: github.event_name == '"'"'pull_request'"'"'"; inc = 0 }
  { print }' "$ROOT/.github/workflows/ci.yml" > "$WORK/conditional.yml"
expect "parity: a Coverage build step under an if: fails" 1 parity "$WORK/conditional.yml"
if grep -q "job 'coverage' runs .* only under a step 'if:'" "$WORK/out"; then
  pass "parity: it says the call is conditional"
else
  fail "parity: it says the call is conditional"; sed 's/^/     /' "$WORK/out"
fi
# A plugin the Build tests job builds on top of the script, spelled so no
# literal `-p` or `release/<name>.wasm` appears.
awk '/^  build-tests:/ { inc = 1 }
  inc && /run: \.\/scripts\/ci-build-plugins\.sh/ {
    print; print "      - name: One more plugin"; print "        run: |"
    print "          cargo build --package new_plugin --target wasm32-wasip1 --release"
    print "          p=new_plugin"
    print "          cp \"target/wasm32-wasip1/release/$p.wasm\" \"plugins/$p/\""
    inc = 0; next }
  { print }' "$ROOT/.github/workflows/ci.yml" > "$WORK/extra-step.yml"
expect "parity: a Build-tests-only plugin build beside the script fails" 1 parity "$WORK/extra-step.yml"
if grep -q "job 'build-tests' builds or copies wasm32-wasip1 plugins outside" "$WORK/out" && grep -q "keeps its own list" "$WORK/out"; then
  pass "parity: it names the extra build, --package included"
else
  fail "parity: it names the extra build, --package included"; sed 's/^/     /' "$WORK/out"
fi
# A list command that fails, or prints nothing, is not an empty list that passes.
printf '#!/bin/sh\nexit 3\n' > "$WORK/list-fails.sh"
printf '#!/bin/sh\nexit 0\n' > "$WORK/list-empty.sh"
chmod +x "$WORK/list-fails.sh" "$WORK/list-empty.sh"
parity_with() { CI_BUILD_PLUGINS_SCRIPT="$1" "$ROOT/scripts/ci-check-plugin-build-parity.sh" "$ROOT/.github/workflows/ci.yml"; }
expect "parity: a failing --list fails" 1 parity_with "$WORK/list-fails.sh"
expect "parity: an empty --list fails" 1 parity_with "$WORK/list-empty.sh"
# A job building a set it reads from a file is its own business.
cat "$ROOT/.github/workflows/ci.yml" > "$WORK/from-file.yml"
cat >> "$WORK/from-file.yml" <<'YML'
  extra:
    steps:
      - run: |
          PLUGINS=$(cat list.txt)
          cargo build $(printf -- '-p %s ' $PLUGINS) --target wasm32-wasip1 --release
          for p in $PLUGINS; do cp "target/wasm32-wasip1/release/$p.wasm" "plugins/$p/"; done
YML
expect "parity: a build whose list is read from a file passes" 0 parity "$WORK/from-file.yml"

# ── ci-check-no-static-aws-keys.sh (BG16) ────────────────────────────────────

keys() { # keys <workflow text>: the check run on a directory holding it
  rm -rf "$WORK/wf" && mkdir "$WORK/wf" && printf '%s\n' "$1" > "$WORK/wf/w.yml"
  "$ROOT/scripts/ci-check-no-static-aws-keys.sh" "$WORK/wf"
}
expect "keys: the repository's workflows pass" 0 "$ROOT/scripts/ci-check-no-static-aws-keys.sh"
expect "keys: an OIDC role passes" 0 keys '      - uses: aws-actions/configure-aws-credentials@v4
        with:
          role-to-assume: arn:aws:iam::111122223333:role/trovato-ci
          aws-region: eu-south-1'
expect "keys: an access key ID fails" 1 keys '        run: echo AKIAIOSFODNN7EXAMPLE'
expect "keys: a session key ID fails" 1 keys '        run: echo ASIAIOSFODNN7EXAMPLE'
expect "keys: aws-access-key-id given to an action fails" 1 keys '        with:
          aws-access-key-id: ${{ secrets.AWS_KEY }}'
expect "keys: aws-secret-access-key given to an action fails" 1 keys '        with:
          aws-secret-access-key: ${{ secrets.AWS_SECRET }}'
expect "keys: AWS_SECRET_ACCESS_KEY from a repository secret fails" 1 keys '    env:
      AWS_SECRET_ACCESS_KEY: ${{ secrets.AWS_SECRET }}'
expect "keys: AWS_ACCESS_KEY_ID set in a run step fails" 1 keys '        run: AWS_ACCESS_KEY_ID=minio ./x.sh'
expect "keys: a commented-out key setting passes" 0 keys '      # AWS_SECRET_ACCESS_KEY: is never set here'
expect "keys: a quoted AWS_ACCESS_KEY_ID fails" 1 keys '    env:
      "AWS_ACCESS_KEY_ID": ${{ secrets.K }}'
expect "keys: a quoted aws-access-key-id input fails" 1 keys '        with:
          '"'"'aws-access-key-id'"'"': ${{ secrets.K }}'
expect "keys: AWS_SESSION_TOKEN set fails" 1 keys '    env:
      AWS_SESSION_TOKEN: ${{ secrets.T }}'
expect "keys: aws configure set of a key fails" 1 keys '        run: aws configure set aws_secret_access_key "$S"'
expect "keys: a local action is checked too" 1 bash -c 'd=$(mktemp -d) && printf "runs:\n  env:\n    AWS_ACCESS_KEY_ID: x\n" > "$d/action.yml" && "$0" "$d"' "$ROOT/scripts/ci-check-no-static-aws-keys.sh"

# ── ci-check-pinned-images.sh (BG16) ─────────────────────────────────────────

pinned() { printf '%s\n' "$1" > "$WORK/Dockerfile"; "$ROOT/scripts/ci-check-pinned-images.sh" "$WORK/Dockerfile"; }
expect "keys: aws configure set with a profile fails" 1 keys '        run: aws configure set profile.ci.aws_access_key_id ${{ secrets.K }}'
expect "keys: a credentials file written by a step fails" 1 keys '        run: printf "aws_secret_access_key=%s\n" "${{ secrets.K }}" >> ~/.aws/credentials'
expect "keys: a missing directory fails" 1 "$ROOT/scripts/ci-check-no-static-aws-keys.sh" "$WORK/no-such-directory"
expect "keys: a # earlier on the line hides nothing" 1 keys '        run: curl https://example.com/#a && aws configure set aws_access_key_id $K'
expect "keys: a comment line is not a hit" 0 keys '      # never set aws_access_key_id here: OIDC only'
expect "keys: a setting in upper case fails" 1 keys '        run: aws configure set AWS_SECRET_ACCESS_KEY "$S"'
mkdir -p "$WORK/tree/scripts" "$WORK/tree/.github/workflows" "$WORK/tree/.github/actions/a"
cp "$ROOT/scripts/ci-check-no-static-aws-keys.sh" "$WORK/tree/scripts/"
printf 'on: push\n' > "$WORK/tree/.github/workflows/ok.yml"
printf 'runs:\n  steps:\n    - run: echo AKIAIOSFODNN7EXAMPLE\n' > "$WORK/tree/.github/actions/a/action.yml"
expect "keys: with no argument, .github/actions is checked too" 1 "$WORK/tree/scripts/ci-check-no-static-aws-keys.sh"
expect "pinned: a missing Dockerfile fails" 1 "$ROOT/scripts/ci-check-pinned-images.sh" "$WORK/no-such-Dockerfile"
expect "pinned: COPY --from an earlier stage passes" 0 pinned 'FROM debian@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS base
COPY --from=base /a /b'
expect "pinned: COPY --from an unpinned image fails" 1 pinned 'FROM debian@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
COPY --from=busybox:latest /bin/sh /sh'
expect "pinned: RUN --mount from an unpinned image fails" 1 pinned 'FROM debian@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
RUN --mount=type=bind,from=alpine,target=/x true'
expect "pinned: the repository's Dockerfile passes" 0 "$ROOT/scripts/ci-check-pinned-images.sh"
expect "pinned: digests and stage names pass" 0 pinned 'ARG BASE_REGISTRY=docker.io/library
FROM ${BASE_REGISTRY}/rust:1-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94 AS chef
FROM chef AS cook
FROM --platform=linux/arm64 debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e'
expect "pinned: a tag alone fails" 1 pinned 'FROM debian:bookworm-slim'
expect "pinned: an empty digest fails" 1 pinned 'FROM debian:bookworm-slim@sha256:'
expect "pinned: a short digest fails" 1 pinned 'FROM debian@sha256:e67eeead'
expect "pinned: a tag after --platform fails" 1 pinned 'FROM --platform=linux/amd64 rust:1-bookworm AS chef'
expect "pinned: a stage used before it is defined fails" 1 pinned 'FROM later
FROM debian@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS later'

# ── ci-check-pinned-actions.sh (B681) ────────────────────────────────────────

actions() { # actions <workflow text>: the check run on a directory holding it
  rm -rf "$WORK/wf" && mkdir "$WORK/wf" && printf '%s\n' "$1" > "$WORK/wf/w.yml"
  "$ROOT/scripts/ci-check-pinned-actions.sh" "$WORK/wf"
}
sha=11d5960a326750d5838078e36cf38b85af677262
packages="permissions:
  packages: write"
steps="jobs:
  a:
    steps:"
expect "actions: the repository's workflows pass" 0 "$ROOT/scripts/ci-check-pinned-actions.sh"
for workflow in docker-publish ci-image-mirror advisory-pin-bump refresh-weights; do
  sed -E 's/^( *(- )?uses: [^ @]+@)[0-9a-f]{40}.*/\1v4/' "$ROOT/.github/workflows/$workflow.yml" > "$WORK/$workflow.yml"
  expect "actions: $workflow.yml with movable references fails" 1 "$ROOT/scripts/ci-check-pinned-actions.sh" "$WORK/$workflow.yml"
done
expect "actions: a pinned action in a writing workflow passes" 0 actions "$packages
$steps
      - uses: actions/checkout@$sha # v4.4.0"
expect "actions: a tag in a writing workflow fails" 1 actions "$packages
$steps
      - uses: actions/checkout@$sha # v4.4.0
      - name: Log in
        uses: docker/login-action@v3"
if grep -qF "w.yml:8: docker/login-action@v3 is not pinned" "$WORK/out"; then pass "actions: and the file and line are named"; else fail "actions: and the file and line are named"; sed 's/^/     /' "$WORK/out"; fi
expect "actions: a tag in a read only workflow passes" 0 actions "permissions:
  contents: read
  packages: read
  issues: write
$steps
      - uses: actions/checkout@v4"
for grant in "contents: write" "id-token: write" "\"packages\": \"write\""; do
  expect "actions: a job that grants $grant fails on a tag in another job" 1 actions "$steps
      - uses: actions/checkout@v4
  b:
    permissions:
      $grant"
done
expect "actions: a grant in an inline mapping counts" 1 actions "permissions: { issues: read, contents: write }
$steps
      - uses: actions/checkout@v4"
expect "actions: write-all counts" 1 actions "permissions: write-all
$steps
      - uses: actions/checkout@v4"
expect "actions: a grant in a comment does not count" 0 actions "permissions:
  contents: read # never contents: write
  # packages: write
$steps
      - uses: actions/checkout@v4"
expect "actions: a minted app token counts" 1 actions "$steps
      - uses: actions/create-github-app-token@$sha
      - uses: actions/checkout@v5"
expect "actions: a short SHA fails" 1 actions "$packages
$steps
      - uses: actions/checkout@11d5960"
expect "actions: a branch whose name holds a SHA fails" 1 actions "$packages
$steps
      - uses: actions/checkout@v$sha"
expect "actions: no reference at all fails" 1 actions "$packages
$steps
      - uses: actions/checkout"
expect "actions: a value on the next line fails" 1 actions "$packages
$steps
      - uses: >-
          actions/checkout@$sha"
expect "actions: a quoted tag in an inline step fails" 1 actions "$packages
$steps [{ name: x, \"uses\": 'actions/checkout@v4' }]"
expect "actions: a quoted SHA passes" 0 actions "$packages
$steps
      - uses: \"actions/checkout@$sha\""
expect "actions: a local action and a local workflow pass" 0 actions "$packages
jobs:
  a:
    uses: ./.github/workflows/infrastructure.yml
  b:
    steps:
      - uses: ./.github/actions/x"
expect "actions: a reusable workflow at a branch fails" 1 actions "$packages
jobs:
  a:
    uses: owner/repo/.github/workflows/x.yml@main"
expect "actions: a docker image by tag fails" 1 actions "$packages
$steps
      - uses: docker://alpine:3"
expect "actions: a docker image by digest passes" 0 actions "$packages
$steps
      - uses: docker://alpine:3@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e"
expect "actions: a # inside a quoted name hides no step" 1 actions "$packages
$steps
      - { name: \"Build #1\", uses: actions/checkout@v4 }"
expect "actions: a # inside a quoted name hides no grant" 1 actions "jobs:
  a: { name: \"Build #1\", permissions: { issues: read, contents: write }, steps: [{ uses: actions/checkout@v4 }] }"
expect "actions: a minting action named on the next line counts" 1 actions "permissions:
  contents: read
$steps
      - uses:
          actions/create-github-app-token@$sha
      - uses: actions/checkout@v5"
if grep -qF "w.yml:8: actions/checkout@v5 is not pinned" "$WORK/out"; then pass "actions: and the tag after it is named"; else fail "actions: and the tag after it is named"; sed 's/^/     /' "$WORK/out"; fi
expect "actions: an action of another name given an app's private key counts" 1 actions "$steps
      - uses: owner/mint@$sha
        with:
          private-key: \${{ secrets.K }}
      - uses: actions/checkout@v5"
expect "actions: a script that mints an app token counts" 1 actions "$steps
      - uses: actions/checkout@v5
      - run: |
          curl -X POST https://api.github.com/app/installations/\$ID/access_tokens"
expect "actions: a script that prints a grant makes no writer" 0 actions "permissions:
  contents: read
$steps
      - uses: actions/checkout@v4
      - run: echo 'contents: write'
      - run: |
          permissions:
            contents: write
      - run: echo 'permissions: write-all'"
expect "actions: an input named like a grant makes no writer" 0 actions "$steps
      - uses: actions/checkout@v4
        with:
          contents: write"
expect "actions: a grant over several lines of a mapping counts" 1 actions "permissions: {
  issues: read,
  contents:
    write }
$steps
      - uses: actions/checkout@v4"
expect "actions: a grant by alias counts" 1 actions "env: &all
  contents: write
permissions: *all
$steps
      - uses: actions/checkout@v4"
expect "actions: a missing file fails" 1 "$ROOT/scripts/ci-check-pinned-actions.sh" "$WORK/no-such.yml"
}

recipe_cases() {
# ── ci-check-docker-recipe.sh (B219b) ────────────────────────────────────────

# The repository's Dockerfile, and the planner stage it had before, whose
# recipe listed the test targets: a new test file rebuilt every dependency.
recipe_with() { printf 'FROM chef AS planner\nCOPY . .\nRUN %s\n\nFROM chef AS cook\n' "$1" > "$WORK/Dockerfile"; "$ROOT/scripts/ci-check-docker-recipe.sh" "$WORK/Dockerfile"; }
expect "recipe: a new test file leaves the Dockerfile's dependency layer cached" 0 "$ROOT/scripts/ci-check-docker-recipe.sh"
expect "recipe: a planner that keeps the test targets fails" 1 recipe_with 'cargo chef prepare --recipe-path recipe.json'
if grep -q 'adding crates/kernel/tests/zz_recipe_check_test.rs changes the recipe' "$WORK/out"; then pass "recipe: and the test file is named"; else fail "recipe: and the test file is named"; sed 's/^/     /' "$WORK/out"; fi
# One rm for all it finds: a dirname and an rm for each of sixty manifests, in
# each of 26 recipes, was half of what these cases took (B575ca).
expect "recipe: a planner that splits the paths it finds fails" 1 recipe_with 'set --; for m in $(find . -mindepth 2 -name Cargo.toml); do c=${m%/*}; set -- "$@" "$c/tests" "$c/benches" "$c/examples" "$c/src/bin"; done; rm -rf "$@" && cargo chef prepare --recipe-path recipe.json'
if grep -q 'deletes a/tests/kept.rs' "$WORK/out"; then pass "recipe: and what it deleted is named"; else fail "recipe: and what it deleted is named"; sed 's/^/     /' "$WORK/out"; fi
if grep -q 'adding crates/ci-tools/src/main.rs changes the recipe' "$WORK/out"; then pass "recipe: a new main binary the image does not build is named"; else fail "recipe: a new main binary the image does not build is named"; sed 's/^/     /' "$WORK/out"; fi
# Planners of its own, not edits of the Dockerfile's: the first keeps every
# field, the second deletes one's name from any table.
no_targets='rm -rf crates/*/tests crates/*/benches crates/*/examples crates/*/src/bin crates/ci-tools/src/main.rs plugins/*/tests benchmarks/*/tests'
expect "recipe: a planner that keeps the descriptive manifest fields fails" 1 recipe_with "$no_targets && cargo chef prepare --recipe-path recipe.json"
if grep -q "editing a manifest's description changes the recipe" "$WORK/out"; then pass "recipe: and the field is named"; else fail "recipe: and the field is named"; sed 's/^/     /' "$WORK/out"; fi
expect "recipe: a planner that deletes those names from every table fails" 1 recipe_with "$no_targets && find . -name Cargo.toml -exec sed -i.orig '/^readme *=/d' {} + && cargo chef prepare --recipe-path recipe.json"
if grep -q "what add_feature does" "$WORK/out"; then pass "recipe: and the feature it lost is named"; else fail "recipe: and the feature it lost is named"; sed 's/^/     /' "$WORK/out"; fi
expect "recipe: a recipe that never changes fails" 1 recipe_with 'true cargo chef prepare; echo x > recipe.json'
expect "recipe: a Dockerfile with no planner stage fails" 1 "$ROOT/scripts/ci-check-docker-recipe.sh" /dev/null
}

deploy_cases() {
# ── deploy/aws/scripts/rotate-smtp-key.sh (BG16b) ───────────────────────────
# Run against stand-ins for aws and kubectl that keep the SMTP user's keys
# (oldest first) and the mail secret in files, and log what was deleted.

mkdir -p "$WORK/rot/bin"
cat > "$WORK/rot/bin/aws" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
s="$ROT_STATE"
arg() { local want=$1; shift; while [ $# -gt 0 ]; do [ "$1" = "$want" ] && { echo "$2"; return; }; shift; done; }
case "$1 $2" in
  "iam list-access-keys")
    # The file holds the keys oldest first; without the sort the script asks
    # for, they come newest first.
    case "$*" in
      *"sort_by(AccessKeyMetadata, &CreateDate)"*) cat "$s/keys" ;;
      *) read -r -a k < "$s/keys" || true; for ((i = ${#k[@]} - 1; i >= 0; i--)); do printf '%s ' "${k[$i]}"; done ;;
    esac ;;
  "iam create-access-key")
    printf ' NEWKEY' >> "$s/keys"
    echo '{"AccessKey":{"AccessKeyId":"NEWKEY","SecretAccessKey":"made-up-secret"}}' ;;
  "iam delete-access-key")
    id=$(arg --access-key-id "$@"); echo "deleted $id" >> "$s/log"
    read -r -a k < "$s/keys" || true; out=""; for x in "${k[@]}"; do [ "$x" = "$id" ] || out="$out $x"; done
    printf '%s' "$out" > "$s/keys" ;;
  "secretsmanager get-secret-value") cat "$s/secret" ;;
  "secretsmanager put-secret-value")
    if [ -e "$s/put-fails" ]; then exit 1; fi
    f=$(arg --secret-string "$@"); cat "${f#file://}" > "$s/secret" ;;
  *) echo "unexpected aws $*" >&2; exit 1 ;;
esac
STUB
cat > "$WORK/rot/bin/kubectl" <<'STUB'
#!/usr/bin/env bash
# kubectl --context <c> -n <ns> <verb> ...
case "$5 $6" in
  "get deployment")
    if [ -e "$ROT_STATE/unreachable" ]; then echo "Unable to connect to the server: dial tcp: i/o timeout" >&2; exit 1; fi
    if [ -e "$ROT_STATE/no-servers" ] && [ "$4" = second ]; then echo "Error from server (NotFound): deployments.apps \"trovato\" not found" >&2; exit 1; fi ;;
  get*) if [ -e "$ROT_STATE/on-postmark" ] && [ "$4" = second ]; then exit 0; fi
    if [ -e "$ROT_STATE/stale" ]; then printf OLDKEY; else jq -r .smtp_username "$ROT_STATE/secret" | tr -d '\n'; fi | openssl base64 -A ;;
  annotate*) ;;
  rollout*) echo "$6 $4" >> "$ROT_STATE/log" ;;
  *) echo "unexpected kubectl $*" >&2; exit 1 ;;
esac
STUB
printf '#!/bin/sh\n' > "$WORK/rot/bin/sleep"
chmod +x "$WORK/rot/bin/aws" "$WORK/rot/bin/kubectl" "$WORK/rot/bin/sleep"

# smtp <key> <region>: lib.sh's smtp_password.
smtp() { ( TMPDIR="$WORK" && source "$ROOT/deploy/aws/scripts/lib.sh" && smtp_password "$1" "$2" ); }

# rotate <keys oldest first> <key in the secret>: one run; the state is left
# in $WORK/rot/state (keys, secret, log).
rotate() {
  rm -rf "$WORK/rot/state" && mkdir "$WORK/rot/state"
  printf '%s' "$1" > "$WORK/rot/state/keys"
  printf '{"smtp_username":"%s","smtp_password":"p"}' "$2" > "$WORK/rot/state/secret"
  : > "$WORK/rot/state/log"
  [ -z "${3:-}" ] || touch "$WORK/rot/state/$3"
  PATH="$WORK/rot/bin:$PATH" ROT_STATE="$WORK/rot/state" TMPDIR="$WORK" \
    INSTALL_JSON="$(jq '.smtp_user_name = "trovato-ses-smtp" | .sites.second = .sites["trovato-rs"]' "$ROOT/deploy/aws/scripts/testdata/install-output.json")" \
    "$ROOT/deploy/aws/scripts/rotate-smtp-key.sh"
}
rot_state() { # rot_state <name>: keys, the key in the secret, what was deleted
  { printf 'keys:%s\n' "$(cat "$WORK/rot/state/keys")"
    printf 'secret: %s\n' "$(jq -r .smtp_username "$WORK/rot/state/secret")"
    sed 's/^/log: /' "$WORK/rot/state/log"; } > "$WORK/rot/$1"
}

expect "rotate: one key is replaced by a new one" 0 rotate "OLDKEY" "OLDKEY"
rot_state one
has "rotate: the secret holds the new key" "$WORK/rot/one" "secret: NEWKEY"
has "rotate: only the new key is left" "$WORK/rot/one" "keys: NEWKEY"
has "rotate: the old key is deleted" "$WORK/rot/one" "log: deleted OLDKEY"
expect "rotate: every site restarts on the new key before the old is deleted" 0 before "$WORK/rot/one" "log: status trovato-rs" "log: deleted OLDKEY"
expect "rotate: the restart comes before its wait" 0 before "$WORK/rot/one" "log: restart trovato-rs" "log: status trovato-rs"
expect "rotate: the second site restarts before the old key is deleted too" 0 before "$WORK/rot/one" "log: status second" "log: deleted OLDKEY"
smtp made-up-secret eu-south-1 > "$WORK/rot/password"; echo >> "$WORK/rot/password"
jq -r .smtp_password "$WORK/rot/state/secret" > "$WORK/rot/stored"
expect "rotate: the secret holds the password derived from the new key" 0 cmp -s "$WORK/rot/password" "$WORK/rot/stored"

expect "rotate: a run that could not store the new key fails" 1 rotate "OLDKEY" "OLDKEY" put-fails
rot_state failed
has "rotate: after a failed store the secret keeps the old key" "$WORK/rot/failed" "secret: OLDKEY"
expect "rotate: a failed store deletes no key" 1 grep -q deleted "$WORK/rot/failed"

# The rerun after that failure: two keys, the secret on the older.
expect "rotate: a rerun after a failed store finishes" 0 rotate "OLDKEY STRAYKEY" "OLDKEY"
rot_state stray
has "rotate: the rerun stores a fresh key" "$WORK/rot/stray" "secret: NEWKEY"
has "rotate: the rerun leaves only the fresh key" "$WORK/rot/stray" "keys: NEWKEY"
has "rotate: the rerun deletes the key that was never stored" "$WORK/rot/stray" "log: deleted STRAYKEY"
has "rotate: the rerun deletes the old key" "$WORK/rot/stray" "log: deleted OLDKEY"
expect "rotate: the rerun restarts the sites before deleting the old key" 0 before "$WORK/rot/stray" "log: status trovato-rs" "log: deleted OLDKEY"

# The rerun after a stop between storing and deleting: the secret on the newer.
expect "rotate: a rerun after storing finishes" 0 rotate "OLDKEY STOREDKEY" "STOREDKEY"
rot_state stored
has "rotate: the stored key stays in the secret" "$WORK/rot/stored" "secret: STOREDKEY"
has "rotate: only the stored key is left" "$WORK/rot/stored" "keys: STOREDKEY"
expect "rotate: the stored key is never deleted" 1 grep -q "deleted STOREDKEY" "$WORK/rot/stored"

expect "rotate: two keys, neither in the secret, fails" 1 rotate "AKEY BKEY" "CKEY"
rot_state neither
expect "rotate: and deletes nothing" 1 grep -q deleted "$WORK/rot/neither"
expect "rotate: one key that is not in the secret fails" 1 rotate "AKEY" "CKEY"
expect "rotate: a site not added yet is skipped" 0 rotate "OLDKEY" "OLDKEY" no-servers
rot_state skipped
has "rotate: the key is still rotated" "$WORK/rot/skipped" "log: deleted OLDKEY"
expect "rotate: the site with servers is restarted" 0 grep -q "restart trovato-rs" "$WORK/rot/skipped"
expect "rotate: the site without servers is not restarted" 1 grep -q "restart second" "$WORK/rot/skipped"
# A site on Postmark alone: its Secret has no SMTP login, and never takes one.
expect "rotate: beside a site on Postmark" 0 rotate "OLDKEY" "OLDKEY" on-postmark
rot_state postmark
has "rotate: the old key is deleted there too" "$WORK/rot/postmark" "log: deleted OLDKEY"
expect "rotate: the site on SES is restarted" 0 grep -q "restart trovato-rs" "$WORK/rot/postmark"
expect "rotate: the one on Postmark is not" 1 grep -q "restart second" "$WORK/rot/postmark"
expect "rotate: a cluster it cannot reach fails" 1 rotate "OLDKEY" "OLDKEY" unreachable
rot_state unreachable
expect "rotate: and deletes no key" 1 grep -q deleted "$WORK/rot/unreachable"
expect "rotate: a site whose secret never takes the new key fails" 1 rotate "OLDKEY" "OLDKEY" stale
rot_state stale
has "rotate: then the old key is kept" "$WORK/rot/stale" "keys:OLDKEY NEWKEY"
expect "rotate: then no site is restarted" 1 grep -q restart "$WORK/rot/stale"

# ── deploy/aws/scripts/deploy.sh and rollback.sh (BG16b) ────────────────────
# A stand-in kubectl keeps one site's Deployment in files: its image, its
# revisions (one image a line, as `rollout undo` would see them) and the
# previous-image annotation; and each migrate Job by name, which completes
# unless $DEP_STATE/fail is there. Every apply, delete and restart is logged
# in order.

mkdir -p "$WORK/dep/bin"
cat > "$WORK/dep/bin/kubectl" <<'STUB'
#!/usr/bin/env bash
s="$DEP_STATE"
shift 2 # --context <c>
[ "$1" != -n ] || shift 2
log() { echo "$*" >> "$s/log"; }
revision() { cat "$s/image" >> "$s/revisions"; }
case "$1 $2" in
  "get job")
    [ -e "$s/job-$3" ] || exit 1
    state=$(cat "$s/job-$3")
    case "$*" in
      *'?(@.type=="Failed")'*) [ "$state" = Failed ] && echo True ;;
      *jsonpath*) echo "$state " ;;
    esac ;;
  "delete job") rm -f "$s/job-$3"; log "deleted job $3" ;;
  "get secret") printf token | openssl base64 -A ;;
  "logs job/check-"*) cat "$s/check-says" 2>/dev/null || printf 'Release: 2.0.0\nPrevious release: 1.10.0\nRollback floor: none\n' ;;
  "logs job/version-"*) cat "$s/${2#job/}" 2>/dev/null || cat "$s/version-says" 2>/dev/null || echo "trovato 1.10.0" ;;
  "logs job/"*) echo "migration error" ;;
  "apply -f")
    if [ "$3" = - ]; then
      manifest=$(cat)
      name=$(sed -nE 's/^  name: //p' <<< "$manifest" | head -n 1)
      log "$name runs $(sed -nE 's/^ *command: //p' <<< "$manifest")"
      case "$name" in mail-*) broken="$s/fail-mail" ;; check-*) broken="$s/fail-check" ;; version-*) broken="$s/fail-version" ;; *) broken="$s/fail" ;; esac
      if [ -e "$broken" ]; then echo Failed; else echo Complete; fi > "$s/job-$name"
      log "applied job $name"
    else
      sed -nE 's/^ +image: //p' "$3" > "$s/image"; revision; log "applied deployment"
    fi ;;
  "get pods") # each runs the Deployment's image, or the next one of $DEP_STATE/pod-images
    if [ -e "$s/no-pods" ] || [ ! -e "$s/image" ]; then echo '{"items":[]}'; exit 0; fi
    echo '[["p-b2","n-b"],["p-a","n-a"],["p-new",null],["p-b1","n-b"]]' |
      jq -R --rawfile i <(cat "$s/pod-images" 2>/dev/null || cat "$s/image" 2>/dev/null) '
        ($i | split("\n") | map(select(. != ""))) as $i | {items: [fromjson | to_entries[] | {metadata: {name: .value[0]},
          spec: {nodeName: .value[1], containers: [{image: $i[.key % ($i | length)]}]}, status: {phase: "Running"}}]}' ;;
  "get nodes") [ ! -e "$s/no-nodes" ] || { echo "Error from server (Forbidden)" >&2; exit 1; }
    echo '{"items":[{"metadata":{"name":"n-a","labels":{"topology.kubernetes.io/zone":"za"}}},{"metadata":{"name":"n-b","labels":{"topology.kubernetes.io/zone":"zb"}}}]}' ;;
  "annotate pod") log "cost $3 ${4#*=}" ;;
  "get deployment")
    case "$*" in *"-o name"*) [ ! -e "$s/unreachable" ] || { echo "Unable to connect to the server" >&2; exit 1; } ;; esac
    [ -e "$s/image" ] || { echo 'Error from server (NotFound): deployments.apps "trovato" not found' >&2; exit 1; }
    case "$*" in
      *previous-image*) cat "$s/previous" 2>/dev/null || true ;;
      *previous-release*) cat "$s/oldest" 2>/dev/null || true ;;
      *rollback-floor*) cat "$s/floor" 2>/dev/null || true ;;
      *rolling-back-from*) cat "$s/from" 2>/dev/null || true ;;
      *jsonpath*) cat "$s/image" ;;
    esac ;;
  "set image") echo "${4#trovato=}" > "$s/image"; revision; log "set image ${4#trovato=}" ;;
  "annotate deployment/trovato")
    for a in "${@:3}"; do
      case "$a" in
        trovato.io/previous-image=*) echo "${a#*=}" > "$s/previous" ;;
        trovato.io/previous-release=*) echo "${a#*=}" > "$s/oldest" ;;
        trovato.io/rollback-floor=*) echo "${a#*=}" > "$s/floor" ;;
        trovato.io/rolling-back-from=*) echo "${a#*=}" > "$s/from"; log "rolling back from ${a#*=}" ;;
        trovato.io/rolling-back-from-) rm -f "$s/from" ;;
      esac
    done ;;
  "rollout restart") revision; log "restarted" ;;
  "rollout undo") tail -n 2 "$s/revisions" | head -n 1 > "$s/image"; revision; log "undo" ;;
  "rollout status") [ ! -e "$s/stuck" ] ;;
  *) echo "unexpected kubectl $*" >&2; exit 1 ;;
esac
STUB
chmod +x "$WORK/dep/bin/kubectl"
# No real waits: a Job that never finishes fails in a moment, not 15 minutes.
printf '#!/usr/bin/env bash\nexit 0\n' > "$WORK/dep/bin/sleep"; chmod +x "$WORK/dep/bin/sleep"
mkdir -p "$WORK/dep/sites/site" "$WORK/dep/state"
printf 'kind: Job\nmetadata:\n  name: migrate-${RELEASE}\nspec:\n  backoffLimit: 3\n  image: ${IMAGE}\n  command: ["./trovato", "migrate"]\n' > "$WORK/dep/sites/site/migrate-job.yaml.template"
printf 'kind: Deployment\n        image: old\n' > "$WORK/dep/sites/site/50-deployment.yaml"
V1="registry.example/trovato@sha256:1111111111111111111111111111111111111111111111111111111111111111"
V2="registry.example/trovato@sha256:2222222222222222222222222222222222222222222222222222222222222222"
V3="registry.example/trovato@sha256:3333333333333333333333333333333333333333333333333333333333333333"
dep() { PATH="$WORK/dep/bin:$PATH" DEP_STATE="$WORK/dep/state" SITES_DIR="$WORK/dep/sites" TMPDIR="$WORK" "$ROOT/deploy/aws/scripts/$1" "${@:2}"; }
restart() { PATH="$WORK/dep/bin:$PATH" DEP_STATE="$WORK/dep/state" kubectl --context trovato -n site rollout restart deployment/trovato; }
dep_state() { # dep_state <name>: the image, the recorded previous image, the log
  { printf 'image: %s\n' "$(cat "$WORK/dep/state/image" 2>/dev/null || true)"
    printf 'previous: %s\n' "$(cat "$WORK/dep/state/previous" 2>/dev/null || true)"
    sed 's/^/log: /' "$WORK/dep/state/log" 2>/dev/null || true; } > "$WORK/dep/$1"
  : > "$WORK/dep/state/log"
}

expect "deploy: a rollback before any deploy fails" 1 dep rollback.sh site
expect "deploy: the first release of a site" 0 dep deploy.sh site "$V1"
dep_state first
expect "deploy: the first release migrates, then applies the Deployment" 0 before "$WORK/dep/first" "log: applied job migrate-111111111111" "log: applied deployment"
expect "deploy: the image is asked before it migrates" 0 before "$WORK/dep/first" 'log: check-111111111111 runs ["./trovato", "migrate", "--check"]' 'log: migrate-111111111111 runs ["./trovato", "migrate"]'
has "deploy: the first release runs its image" "$WORK/dep/first" "image: $V1"
has "deploy: the manifest names the image" "$WORK/dep/sites/site/50-deployment.yaml" "        image: $V1"
expect "deploy: with no earlier release, rollback fails" 1 dep rollback.sh site
expect "deploy: a second release" 0 dep deploy.sh site "$V2"
dep_state second
expect "deploy: the second release migrates, then sets the image" 0 before "$WORK/dep/second" "log: applied job migrate-222222222222" "log: set image $V2"
has "deploy: the second release runs its image" "$WORK/dep/second" "image: $V2"
has "deploy: the release it replaced is recorded" "$WORK/dep/second" "previous: $V1"
# Its servers leave zone by zone: both of zone b after the one of zone a, and
# one that stands nowhere yet has no place in the order.
expect "deploy: the old servers' order is set before the image" 0 before "$WORK/dep/second" "log: cost p-a 0" "log: set image $V2"
expect "deploy: one zone leaves before the next" 0 test "$(grep "^log: cost" "$WORK/dep/second" | sort | tr '\n' ';')" = "log: cost p-a 0;log: cost p-b1 100;log: cost p-b2 100;"

touch "$WORK/dep/state/fail"
expect "deploy: a release whose migration fails fails" 1 dep deploy.sh site "$V3"
dep_state failed
has "deploy: a failed migration leaves the running image" "$WORK/dep/failed" "image: $V2"
expect "deploy: a failed migration sets no image" 1 grep -q "set image" "$WORK/dep/failed"
has "deploy: a failed migration leaves the manifest" "$WORK/dep/sites/site/50-deployment.yaml" "        image: $V2"
rm "$WORK/dep/state/fail"
expect "deploy: the same release again, once the migration is fixed" 0 dep deploy.sh site "$V3"
dep_state retried
expect "deploy: the retry deletes the failed Job and runs it again" 0 before "$WORK/dep/retried" "log: deleted job migrate-333333333333" "log: applied job migrate-333333333333"
has "deploy: the retry runs its image" "$WORK/dep/retried" "image: $V3"
expect "deploy: the running release again" 0 dep deploy.sh site "$V3"
dep_state same
has "deploy: keeps the release before as the way back" "$WORK/dep/same" "previous: $V2"
touch "$WORK/dep/state/unreachable"
expect "deploy: a cluster it cannot ask fails" 1 dep deploy.sh site "$V2"
dep_state unreachable
has "deploy: and leaves the running image" "$WORK/dep/unreachable" "image: $V3"
has "deploy: and the way back" "$WORK/dep/unreachable" "previous: $V2"
expect "deploy: and applies nothing" 1 grep -q "applied deployment" "$WORK/dep/unreachable"
rm "$WORK/dep/state/unreachable"
touch "$WORK/dep/state/stuck"
expect "deploy: a rollout that does not finish fails" 1 dep deploy.sh site "$V3"
rm "$WORK/dep/state/stuck"

# add-site.sh run again on a site with servers: another image is refused
# before anything is touched (tofu and aws stand-ins log any call).
mkdir -p "$WORK/add/bin"
for c in tofu aws; do printf '#!/usr/bin/env bash\necho "%s $*" >> "$DEP_STATE/log"\nexit 1\n' "$c" > "$WORK/add/bin/$c"; chmod +x "$WORK/add/bin/$c"; done
add_site() { PATH="$WORK/add/bin:$WORK/dep/bin:$PATH" DEP_STATE="$WORK/dep/state" SITES_DIR="$WORK/dep/sites" TMPDIR="$WORK" "$ROOT/deploy/aws/scripts/add-site.sh" "$@"; }
: > "$WORK/dep/state/log"
expect "add-site: again with another image fails" 1 add_site site "$V1"
dep_state add
has "add-site: and the site keeps its release" "$WORK/dep/add" "image: $V3"
expect "add-site: and nothing else is called" 1 grep -qE "log: (tofu|aws|applied|set image)" "$WORK/dep/add"

# A restart (a new SMTP key) makes a revision with the same image, so the
# revision before is the same release: rollback must go to the release
# before, which `rollout undo` would not.
expect "deploy: a restart" 0 restart
expect "deploy: rollback after a restart" 0 dep rollback.sh site
dep_state back
has "deploy: rollback runs the release before" "$WORK/dep/back" "image: $V2"
expect "deploy: and leaves zone by zone too" 0 before "$WORK/dep/back" "log: cost p-b1 100" "log: set image $V2"
touch "$WORK/dep/state/no-nodes"
expect "deploy: a session that may not see the nodes" 0 dep deploy.sh site "$V3"
expect "deploy: rolls back all the same" 0 dep rollback.sh site
rm "$WORK/dep/state/no-nodes"
dep_state unordered
expect "deploy: with no order set" 1 grep -q "^log: cost" "$WORK/dep/unordered"
has "deploy: rollback records the release it left" "$WORK/dep/back" "previous: $V3"
has "deploy: rollback updates the manifest" "$WORK/dep/sites/site/50-deployment.yaml" "        image: $V2"
expect "deploy: rollback to a named release" 0 dep rollback.sh site "$V1"
dep_state named
has "deploy: the named release runs" "$WORK/dep/named" "image: $V1"
expect "deploy: a rollback to the running release is refused" 1 dep rollback.sh site "$V1"
# A rollback whose rollout times out, then run again: it finishes that
# rollback (the release it left becomes the way back, the manifest follows)
# and never goes forward to the release it was leaving.
expect "deploy: a release to roll back from" 0 dep deploy.sh site "$V3"
touch "$WORK/dep/state/stuck"
expect "deploy: a rollback that times out fails" 1 dep rollback.sh site
dep_state stuck
has "deploy: until it is up, the release it left is not the way back" "$WORK/dep/stuck" "previous: $V1"
has "deploy: and the manifest still names the release it left" "$WORK/dep/sites/site/50-deployment.yaml" "        image: $V3"
rm "$WORK/dep/state/stuck"
expect "deploy: running it again finishes the rollback" 0 dep rollback.sh site
dep_state finished
has "deploy: still on the release before, not a roll forward" "$WORK/dep/finished" "image: $V1"
expect "deploy: and sets no image" 1 grep -q "set image" "$WORK/dep/finished"
has "deploy: the release it left is now the way back" "$WORK/dep/finished" "previous: $V3"
has "deploy: and the manifest follows" "$WORK/dep/sites/site/50-deployment.yaml" "        image: $V1"
expect "deploy: a third run is refused" 1 dep rollback.sh site "$V1"

# A release the schema may not take (one was skipped) stops the deploy before
# anything changes; a rollback past a security release does too.
touch "$WORK/dep/state/fail-check"
expect "deploy: a skipped release is refused" 1 dep deploy.sh site "$V2"
dep_state refused
has "deploy: and leaves the running image" "$WORK/dep/refused" "image: $V1"
expect "deploy: and migrates nothing" 1 grep -qE "log: (applied job migrate|set image|cost)" "$WORK/dep/refused"
rm "$WORK/dep/state/fail-check"
# The schema supports only the release before the newest one: after an upgrade
# that skipped releases, the image it replaced is no way back.
echo "trovato 1.9.0" > "$WORK/dep/state/version-says"
expect "deploy: a rollback to two releases before is refused" 1 dep rollback.sh site
cp "$WORK/out" "$WORK/dep/says"
expect "deploy: and says which release is the oldest" 0 grep -q "none older than 1.10.0" "$WORK/dep/says"
dep_state skipped
expect "deploy: and changes nothing" 1 grep -qE "log: (set image|cost|rolling back)" "$WORK/dep/skipped"
rm "$WORK/dep/state/version-says"
printf 'Release: 1.10.0\nPrevious release: 1.9.0\nRollback floor: 1.9.0\n' > "$WORK/dep/state/check-says"
expect "floor: a security release deploys" 0 dep deploy.sh site "$V3"
expect "floor: and is recorded on the Deployment" 0 grep -qx 1.9.0 "$WORK/dep/state/floor"
dep_state floor
echo "trovato 1.8.3" > "$WORK/dep/state/version-says"
expect "floor: a rollback to the release before it is refused" 1 dep rollback.sh site
cp "$WORK/out" "$WORK/dep/says"
expect "floor: and says what to do instead" 0 grep -q "Go forward instead" "$WORK/dep/says"
dep_state below
has "floor: and leaves the running image" "$WORK/dep/below" "image: $V3"
expect "floor: and changes nothing" 1 grep -qE "log: (set image|cost|rolling back)" "$WORK/dep/below"
expect "floor: so is one to a named image" 1 dep rollback.sh site "$V2"
echo "no such file" > "$WORK/dep/state/version-says"
expect "floor: an image that does not say its release is refused" 1 dep rollback.sh site
touch "$WORK/dep/state/fail-version"
expect "floor: so is one that does not run" 1 dep rollback.sh site
rm "$WORK/dep/state/fail-version"
echo "trovato 1.10.0" > "$WORK/dep/state/version-says"
expect "floor: a rollback to a release above it" 0 dep rollback.sh site
dep_state above
has "floor: runs that release" "$WORK/dep/above" "image: $V1"
# After that rollback the servers are behind the schema: a release after it
# would pass its own check and still migrate two releases past them.
echo "trovato 1.8.3" > "$WORK/dep/state/version-says"
expect "deploy: a release two past the running servers is refused" 1 dep deploy.sh site "$V2"
dep_state behind
expect "deploy: and it migrates nothing" 1 grep -qE "log: (applied job migrate|set image|cost)" "$WORK/dep/behind"
touch "$WORK/dep/state/no-pods"
expect "deploy: with the servers stopped it deploys" 0 dep deploy.sh site "$V2"
rm "$WORK/dep/state/no-pods" "$WORK/dep/state/version-says"
dep_state stopped
# The rollout of $V2 has not finished: one server still runs the release before.
echo "trovato 1.8.3" > "$WORK/dep/state/version-333333333333"
printf '%s\n' "$V2" "$V3" > "$WORK/dep/state/pod-images"
expect "deploy: a release two past one server of an unfinished rollout is refused" 1 dep deploy.sh site "$V1"
dep_state rollout
expect "deploy: and it migrates nothing then either" 1 grep -qE "log: (applied job migrate|set image|cost)" "$WORK/dep/rollout"
rm "$WORK/dep/state/version-333333333333" "$WORK/dep/state/pod-images"
# Cut off once the migration may have run, the deploy has left its marks.
rm "$WORK/dep/state/floor" "$WORK/dep/state/oldest" "$WORK/dep/state/job-migrate-111111111111"
touch "$WORK/dep/state/fail"
expect "floor: a deploy that stops at the migration" 1 dep deploy.sh site "$V1"
rm "$WORK/dep/state/fail"
expect "floor: has recorded the security release" 0 grep -qx 1.9.0 "$WORK/dep/state/floor"
expect "floor: and the oldest release that may serve" 0 grep -qx 1.9.0 "$WORK/dep/state/oldest"
rm "$WORK/dep/state/check-says"
dep rollback.sh site >/dev/null 2>&1 # to V1, for the cases below
touch "$WORK/dep/state/stuck"
dep rollback.sh site >/dev/null 2>&1 || true
rm "$WORK/dep/state/stuck"
has "deploy: a stopped rollback is marked" "$WORK/dep/state/from" "$V1"
expect "deploy: a deploy after it" 0 dep deploy.sh site "$V2"
expect "deploy: ends that rollback" 1 test -e "$WORK/dep/state/from"
expect "deploy: a tag instead of a digest is refused" 1 dep deploy.sh site registry.example/trovato:latest
expect "deploy: a rollback to a tag is refused" 1 dep rollback.sh site registry.example/trovato:latest

# A site on Postmark (BG16e): its first release enables the plugin after the
# migrations and before any server starts, for a server refuses to start on a
# mail transport that is not enabled. Later releases do not run the job again.
printf 'kind: Job\nmetadata:\n  name: mail-${RUN}\nspec:\n  image: ${IMAGE}\n' > "$WORK/dep/sites/site/mail-job.yaml.template"
rm -rf "$WORK/dep/state" && mkdir "$WORK/dep/state"
expect "deploy: the first release of a site on Postmark" 0 dep deploy.sh site "$V1"
dep_state mail
sed -E 's/(applied job mail)-[0-9a-z]+$/\1/' "$WORK/dep/mail" > "$WORK/dep/mail-named"
expect "deploy: the plugin is enabled after the migrations" 0 before "$WORK/dep/mail-named" "log: applied job migrate-111111111111" "log: applied job mail"
expect "deploy: and before any server starts" 0 before "$WORK/dep/mail-named" "log: applied job mail" "log: applied deployment"
expect "deploy: a second release of it" 0 dep deploy.sh site "$V2"
dep_state mail2
expect "deploy: does not run the mail job again" 1 grep -q "applied job mail" "$WORK/dep/mail2"
rm -rf "$WORK/dep/state" && mkdir "$WORK/dep/state" && touch "$WORK/dep/state/fail-mail"
expect "deploy: a site whose mail job fails fails" 1 dep deploy.sh site "$V1"
dep_state mail3
expect "deploy: and starts no server" 1 grep -q "applied deployment" "$WORK/dep/mail3"
rm -f "$WORK/dep/sites/site/mail-job.yaml.template"

# ── deploy/aws/scripts/lib.sh check_site (BG16b) ────────────────────────────
site_name() { ( TMPDIR="$WORK" && source "$ROOT/deploy/aws/scripts/lib.sh" && check_site "$1" ); }
scratch_site() { ( export TROVATO_ENV=scratch TMPDIR="$WORK" && source "$ROOT/deploy/aws/scripts/lib.sh" && check_site "$1" ); }
expect "site: scratch takes the site scratch" 0 scratch_site scratch
expect "site: scratch refuses a production name" 1 scratch_site trovato-rs
expect "site: production refuses the name scratch" 1 site_name scratch
expect "site: three characters pass" 0 site_name abc
expect "site: twenty characters pass" 0 site_name abcdefghij0123456789
expect "site: a hyphen inside passes" 0 site_name trovato-rs
expect "site: two characters fail" 1 site_name ab
expect "site: twenty-one characters fail" 1 site_name abcdefghij0123456789x
expect "site: a trailing hyphen fails" 1 site_name trovato-
expect "site: a leading digit fails" 1 site_name 1site
expect "site: upper case fails" 1 site_name Site
expect "site: the dba namespace is refused" 1 site_name trovato-dba
expect "site: the shared secrets' name is refused" 1 site_name shared
expect "site: a kube- namespace is refused" 1 site_name kube-system
expect "site: external-secrets is refused" 1 site_name external-secrets
expect "site: default is refused" 1 site_name default
expect "site: dba is refused" 1 site_name dba
expect "site: an aws- name is refused" 1 site_name aws-site
expect "site: an eks- name is refused" 1 site_name eks-site
expect "site: an amazon- name is refused" 1 site_name amazon-site
expect "site: postgres is refused" 1 site_name postgres
expect "site: template1 is refused" 1 site_name template1
expect "site: rdsadmin is refused" 1 site_name rdsadmin

# ── deploy/aws/scripts/lib.sh smtp_password (BG16b) ─────────────────────────
# AWS's derivation (https://docs.aws.amazon.com/ses/latest/dg/smtp-credentials.html)
# of a made-up key; the expected value was computed separately (and is
# computed again below with openssl). A wrong password here would have
# rotation delete the key that works.
smtp "made-up-secret-for-the-derivation-test" eu-south-1 > "$WORK/smtp"; echo >> "$WORK/smtp"
has "smtp: the derived password matches an independent implementation" "$WORK/smtp" "BGXtxB+NOqkE25G/MblHfqhOxzrtR3qtiPY2rZXIHKX6"
smtp_openssl() { # the same chain with openssl, key on the command line
  local sig h; sig=$(printf 11111111 | openssl dgst -sha256 -mac HMAC -macopt "key:AWS4$1" -binary | xxd -p -c 256)
  for h in "$2" ses aws4_request SendRawEmail; do sig=$(printf '%s' "$h" | openssl dgst -sha256 -mac HMAC -macopt "hexkey:$sig" -binary | xxd -p -c 256); done
  { printf '\004'; printf '%s' "$sig" | xxd -r -p; } | openssl base64 -A
}
expect "smtp: openssl computes the same password" 0 test "$(smtp_openssl made-up-secret-for-the-derivation-test eu-south-1)" = "BGXtxB+NOqkE25G/MblHfqhOxzrtR3qtiPY2rZXIHKX6"
# Every program it runs is logged with its arguments: the key is in none.
mkdir -p "$WORK/argv"
for c in perl openssl xxd; do
  real=$(command -v "$c" || true); [ -n "$real" ] || continue
  printf '#!/bin/sh\nprintf "%%s\\n" "$*" >> "%s/log"\nexec "%s" "$@"\n' "$WORK/argv" "$real" > "$WORK/argv/$c"; chmod +x "$WORK/argv/$c"
done
: > "$WORK/argv/log"
PATH="$WORK/argv:$PATH" smtp "made-up-secret-for-the-derivation-test" eu-south-1 > /dev/null
expect "smtp: something ran" 0 test -s "$WORK/argv/log"
expect "smtp: the key is on no command line" 1 grep -q made-up-secret "$WORK/argv/log"
mkdir -p "$WORK/noperl" && printf '#!/bin/sh\nexit 1\n' > "$WORK/noperl/perl" && chmod +x "$WORK/noperl/perl"
expect "smtp: a failing perl is an error, not a wrong password" 1 env PATH="$WORK/noperl:$PATH" bash -c 'cd "$1" && export TMPDIR="$2" && source deploy/aws/scripts/lib.sh && P="$(smtp_password k eu-south-1)" && echo "$P"' _ "$ROOT" "$WORK"

# ── deploy/aws/scripts/lib.sh has_value (BG16b) ─────────────────────────────
# An AWS error must end the script, not read as "no value": the callers
# write a new value over an empty secret.
mkdir -p "$WORK/hv"
cat > "$WORK/hv/aws" <<'STUB'
#!/usr/bin/env bash
# The query decides "empty": anything but the one has_value sends is refused.
printf '%s\n' "$@" | grep -qxF -- 'length(VersionIdsToStages || `{}`)' || { echo "unexpected query" >&2; exit 2; }
case "$HV" in
  empty) echo 0 ;;
  set) echo 1 ;;
  error) echo "An error occurred (ExpiredTokenException)" >&2; exit 254 ;;
esac
STUB
chmod +x "$WORK/hv/aws"
has_value_of() { ( export HV="$1" PATH="$WORK/hv:$PATH" TMPDIR="$WORK" && source "$ROOT/deploy/aws/scripts/lib.sh" && if has_value s; then echo has; else echo empty; fi ); }
has_value_of set > "$WORK/hv/set" 2>&1 || true; has "secret: a secret with a version has a value" "$WORK/hv/set" "has"
has_value_of empty > "$WORK/hv/empty" 2>&1 || true; has "secret: a secret with no version is empty" "$WORK/hv/empty" "empty"
expect "secret: an AWS error ends the script" 1 has_value_of error
has_value_of error > "$WORK/hv/error" 2>&1 || true
expect "secret: and is never taken for empty" 1 grep -qx empty "$WORK/hv/error"

# ── deploy/aws/scripts/init-secrets.sh (BG16b) ──────────────────────────────
# A stand-in aws keeps the two shared secrets (a file each, absent while
# empty), the cache's token state (none, optional after ROTATE, required
# after SET; SET is refused once it is required, as AWS does) and the SMTP
# user's keys, and logs every change in order.
mkdir -p "$WORK/init/bin"
cat > "$WORK/init/bin/aws" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
s="$INIT_STATE"
arg() { local want=$1; shift; while [ $# -gt 0 ]; do [ "$1" = "$want" ] && { echo "$2"; return; }; shift; done; }
file() { echo "$s/secret-$(arg --secret-id "$@" | tr / _)"; }
case "$1 $2" in
  "secretsmanager describe-secret")
    [ "$(arg --query "$@")" = 'length(VersionIdsToStages || `{}`)' ] || { echo "unexpected query" >&2; exit 2; }
    if [ -e "$(file "$@")" ]; then echo 1; else echo 0; fi ;;
  "secretsmanager get-secret-value") cat "$(file "$@")" ;;
  "secretsmanager put-secret-value")
    f=$(arg --secret-string "$@"); cat "${f#file://}" > "$(file "$@")"; echo "put $(arg --secret-id "$@")" >> "$s/log" ;;
  "elasticache describe-replication-groups")
    if [ "$(cat "$s/auth")" = none ]; then echo False; else echo True; fi ;;
  "elasticache modify-replication-group")
    f=$(arg --cli-input-yaml "$@"); strategy=$(sed -nE 's/^AuthTokenUpdateStrategy: //p' "${f#file://}")
    echo "modify $strategy" >> "$s/log"
    echo "sent $strategy $(sed -nE 's/^AuthToken: "?([^"]*)"?$/\1/p' "${f#file://}")" >> "$s/log"
    case "$strategy $(cat "$s/auth")" in
      "ROTATE "*) echo optional > "$s/auth" ;;
      "SET optional") echo required > "$s/auth" ;;
      *) echo "InvalidParameterCombination" >&2; exit 254 ;;
    esac ;;
  "elasticache wait") ;;
  "iam list-access-keys") cat "$s/keys" ;;
  "iam create-access-key")
    printf ' NEWKEY' >> "$s/keys"; echo "create key" >> "$s/log"
    echo '{"AccessKey":{"AccessKeyId":"NEWKEY","SecretAccessKey":"made-up-secret"}}' ;;
  "iam delete-access-key")
    id=$(arg --access-key-id "$@"); echo "deleted $id" >> "$s/log"
    read -r -a k < "$s/keys" || true; out=""; for x in "${k[@]}"; do [ "$x" = "$id" ] || out="$out $x"; done
    printf '%s' "$out" > "$s/keys" ;;
  *) echo "unexpected aws $*" >&2; exit 1 ;;
esac
STUB
chmod +x "$WORK/init/bin/aws"
# init <auth: none|optional|required> <redis secret JSON or ""> <keys> [mail
# secret JSON]: one run from that state with SES on, given a Postmark token.
POSTMARK_TOKEN=11111111-2222-3333-4444-555555555555
init() {
  local st="$WORK/init/state"
  rm -rf "$st" && mkdir "$st" && : > "$st/log"
  echo "$1" > "$st/auth"
  [ -z "$2" ] || printf '%s' "$2" > "$st/secret-trovato_shared_redis"
  printf '%s' "$3" > "$st/keys"
  [ -z "${4:-}" ] || printf '%s' "$4" > "$st/secret-trovato_shared_mail"
  printf '%s\n' "$POSTMARK_TOKEN" > "$WORK/init/token"
  PATH="$WORK/init/bin:$PATH" INIT_STATE="$st" TMPDIR="$WORK" \
    INSTALL_JSON="$(jq "${INIT_JQ:-.smtp_user_name = \"trovato-ses-smtp\"}" "$ROOT/deploy/aws/scripts/testdata/install-output.json")" \
    "$ROOT/deploy/aws/scripts/init-secrets.sh" ${INIT_ARGS---postmark-token-file "$WORK/init/token"} < /dev/null
}
# sent_is_stored <file> <n>: n tokens went to the cluster, each the stored one.
sent_is_stored() {
  local stored sent
  stored=$(sed -n 's/^token: //p' "$1")
  sent=$(sed -n 's/^log: sent [A-Z]* //p' "$1")
  [ -n "$stored" ] && [ "$(printf '%s\n' "$sent" | grep -c .)" -eq "$2" ] && [ -z "$(printf '%s\n' "$sent" | grep -vxF "$stored")" ]
}
init_state() { # init_state <name>: the log and the redis secret's fields
  { sed 's/^/log: /' "$WORK/init/state/log"
    jq -r '"required: \(.required)", "token: \(.token)"' "$WORK/init/state/secret-trovato_shared_redis" 2>/dev/null || true; } > "$WORK/init/$1"
}

expect "init: a new install" 0 init none "" ""
init_state new
expect "init: the token is made optional, then required" 0 before "$WORK/init/new" "log: modify ROTATE" "log: modify SET"
expect "init: the token is stored before the cluster is touched" 0 before "$WORK/init/new" "log: put trovato/shared/redis" "log: modify ROTATE"
has "init: the secret records that the token is required" "$WORK/init/new" "required: true"
has "init: an SMTP key is made" "$WORK/init/new" "log: create key"
expect "init: the cluster gets the stored token, at ROTATE and at SET" 0 sent_is_stored "$WORK/init/new" 2
expect "init: a run again changes nothing" 0 init required "{\"token\":\"T1\",\"required\":true}" "OLDKEY" '{"smtp_username":"OLDKEY","smtp_password":"p","postmark_server_token":"kept"}'
init_state again
expect "init: and sends no SET to a token already required" 1 grep -q modify "$WORK/init/again"
expect "init: and makes no key" 1 grep -q "create key" "$WORK/init/again"
has "init: and keeps the token" "$WORK/init/again" "token: T1"
expect "init: a run that stopped after ROTATE finishes" 0 init optional "{\"token\":\"T1\",\"required\":false}" ""
init_state rotated
has "init: with SET only" "$WORK/init/rotated" "log: modify SET"
expect "init: and no second ROTATE" 1 grep -q "modify ROTATE" "$WORK/init/rotated"
has "init: with the same token" "$WORK/init/rotated" "token: T1"
has "init: then records it required" "$WORK/init/rotated" "required: true"
has "init: and SET sends the stored token" "$WORK/init/rotated" "log: sent SET T1"
expect "init: a run that stopped before ROTATE, token stored" 0 init none "{\"token\":\"T1\",\"required\":false}" ""
init_state stored
has "init: rotates in the stored token, not a new one" "$WORK/init/stored" "token: T1"
has "init: ROTATE sends the stored token" "$WORK/init/stored" "log: sent ROTATE T1"
has "init: and SET too" "$WORK/init/stored" "log: sent SET T1"
expect "init: a key made by a run that never stored it" 0 init required "{\"token\":\"T1\",\"required\":true}" "STRAYKEY"
init_state stray
expect "init: is deleted before the new one is made" 0 before "$WORK/init/stray" "log: deleted STRAYKEY" "log: create key"

# Postmark's server token (BG16e): from a file or a prompt, never an argument.
mail_field() { jq -r --arg k "$1" '.[$k] // ""' "$WORK/init/state/secret-trovato_shared_mail" > "$WORK/init/field"; }
SES_OFF='.smtp_user_name = null'
INIT_JQ="$SES_OFF" expect "init: with SES off" 0 init none "" ""
init_state noses
mail_field postmark_server_token
has "init: the Postmark token is stored" "$WORK/init/field" "$POSTMARK_TOKEN"
expect "init: and no SMTP key is made" 1 grep -q "create key" "$WORK/init/noses"
INIT_JQ="$SES_OFF" init none "" "" > "$WORK/init/printed" 2>&1 || true
expect "init: the token is never printed" 1 grep -q "$POSTMARK_TOKEN" "$WORK/init/printed"
INIT_JQ="$SES_OFF" expect "init: a token stored already is kept" 0 init required '{"token":"T1","required":true}' "" '{"smtp_username":"U","smtp_password":"P","postmark_server_token":"kept"}'
mail_field postmark_server_token
has "init: unchanged" "$WORK/init/field" "kept"
INIT_JQ="$SES_OFF" expect "init: a mail secret with SES's keys only takes the token" 0 init required '{"token":"T1","required":true}' "" '{"smtp_username":"U","smtp_password":"P"}'
mail_field smtp_username
has "init: beside them" "$WORK/init/field" "U"
mail_field postmark_server_token
has "init: and has it" "$WORK/init/field" "$POSTMARK_TOKEN"
INIT_JQ="$SES_OFF" INIT_ARGS="" expect "init: no file and no terminal to ask on fails" 1 init none "" ""
INIT_JQ="$SES_OFF" INIT_ARGS="$POSTMARK_TOKEN" expect "init: a token as an argument is refused" 1 init none "" ""
INIT_JQ="$SES_OFF" INIT_ARGS="$POSTMARK_TOKEN" init none "" "" > "$WORK/init/printed" 2>&1 || true
expect "init: and is not repeated in the error" 1 grep -q "$POSTMARK_TOKEN" "$WORK/init/printed"
POSTMARK_TOKEN="not a token" INIT_JQ="$SES_OFF" expect "init: a file that holds no token fails" 1 init none "" ""

# ── ci-check-host-ports.sh (B371) ───────────────────────────────────────────
# A published host port in Linux's ephemeral range can be held by an outgoing
# connection when Docker binds it; Postgres on 56432 failed the Cluster job so.

ports() { printf 'services:\n  s:\n    ports:\n%s\n' "$1" > "$WORK/compose.yml"; "$ROOT/scripts/ci-check-host-ports.sh" "$WORK/compose.yml"; }
expect "ports: the repository's compose files pass" 0 "$ROOT/scripts/ci-check-host-ports.sh"
expect "ports: a default in the ephemeral range fails" 1 ports '      - "${CLUSTER_PG_PORT:-56432}:5432"'
expect "ports: a plain host port in the ephemeral range fails" 1 ports '      - "40000:80"'
expect "ports: one bound to an address fails too" 1 ports '      - "127.0.0.1:33000:9000"'
expect "ports: one bound to a default address fails too" 1 ports '      - "${PG_BIND:-127.0.0.1}:${CLUSTER_PG_PORT:-56432}:5432"'
expect "ports: a low port on a default address passes" 0 ports '      - "${PG_BIND:-127.0.0.1}:${CLUSTER_PG_PORT:-5432}:5432"'
expect "ports: 32767 passes" 0 ports '      - "${P:-32767}:5432"'
expect "ports: a plain low port passes" 0 ports '      - 8095:80'
expect "ports: a single-quoted mapping in the range fails" 1 ports "      - '56432:5432'"
expect "ports: an unquoted one with a protocol fails" 1 ports '      - 127.0.0.1:40000:80/tcp'
expect "ports: 60999, the top of the range, fails" 1 ports '      - "60999:80"'
expect "ports: 61000, above the range, passes" 0 ports '      - "61000:80"'
long() { printf 'services:\n  s:\n    ports:\n      - target: 5432\n        published: %s\n' "$1" > "$WORK/compose.yml"; "$ROOT/scripts/ci-check-host-ports.sh" "$WORK/compose.yml"; }
expect "ports: a long-form published port in the range fails" 1 long '56432'
expect "ports: a quoted long-form one fails" 1 long '"56432"'
expect "ports: a long-form default in the range fails" 1 long '${P:-56432}'
expect "ports: a long-form low port passes" 0 long '25432'
expect "ports: a missing file fails" 1 "$ROOT/scripts/ci-check-host-ports.sh" "$WORK/no-such-compose.yml"

# ── ci-check-md-inputs.sh (B371) ────────────────────────────────────────────
# A Markdown file a test reads must trigger CI, in both filters.

expect "md inputs: this repository's workflow lists what its tests read" 0 "$ROOT/scripts/ci-check-md-inputs.sh"
mkdir -p "$WORK/md/crates/k/tests"
printf 'fn t() { std::fs::read_to_string(project_root().join("NOTES.md")); }\n' > "$WORK/md/crates/k/tests/t.rs"
trig() { # trig <push list> <pull_request list>
  printf 'on:\n  push:\n    paths:\n      - '"'"'**'"'"'\n      - '"'"'!**/*.md'"'"'\n%s  pull_request:\n    paths:\n      - '"'"'**'"'"'\n%s\nenv:\n  A: 1\n' "$1" "$2" > "$WORK/md/ci.yml"
  "$ROOT/scripts/ci-check-md-inputs.sh" "$WORK/md" "$WORK/md/ci.yml"
}
expect "md inputs: a read file in neither filter fails" 1 trig '' ''
expect "md inputs: a read file in one filter only fails" 1 trig "      - 'NOTES.md'
" ''
expect "md inputs: a read file in both filters passes" 0 trig "      - 'NOTES.md'
" "      - 'NOTES.md'"
printf 'fn t() { tokio::fs::write(dir.join("README.md"), "x"); }\n' > "$WORK/md/crates/k/tests/t.rs"
expect "md inputs: a file written to a temp dir is not an input" 0 trig '' ''
# A directory of notes, read whole (B575cj).
printf 'fn t() { std::fs::read_dir(repo_root().join("notes.d")); }\n' > "$WORK/md/crates/k/tests/t.rs"
expect "md inputs: a directory of notes in neither filter fails" 1 trig '' ''
expect "md inputs: one named without its files fails" 1 trig "      - 'notes.d'
" "      - 'notes.d'
"
expect "md inputs: one in both filters passes" 0 trig "      - 'notes.d/*.md'
" "      - 'notes.d/*.md'"

# ── ci-check-no-gha-cache-to.sh (B421) ──────────────────────────────────────
# A BuildKit cache exported to the Actions cache crowds CI's Rust caches out of
# the shared 10 GB; Docker Publish's layer cache lives in GHCR.

gha() { # gha <workflow text> [file name]: the check run on a directory holding it
  rm -rf "$WORK/gha" && mkdir "$WORK/gha" && printf '%s\n' "$1" > "$WORK/gha/${2:-w.yml}"
  "$ROOT/scripts/ci-check-no-gha-cache-to.sh" "$WORK/gha"
}
expect "gha cache: the repository's workflows pass" 0 "$ROOT/scripts/ci-check-no-gha-cache-to.sh"
expect "gha cache: Docker Publish's old cache lines fail" 1 gha '        uses: docker/build-push-action@v6
        with:
          cache-from: type=gha,scope=${{ matrix.platform }}
          cache-to: type=gha,scope=${{ matrix.platform }},mode=max'
expect "gha cache: Docker Publish's registry cache passes" 0 gha '        uses: docker/build-push-action@v6
        with:
          cache-from: type=registry,ref=${{ env.CACHE_IMAGE }}:buildcache-${{ matrix.arch }}
          cache-to: type=registry,ref=${{ env.CACHE_IMAGE }}:buildcache-${{ matrix.arch }},mode=max,image-manifest=true,oci-mediatypes=true'
expect "gha cache: type=gha in cache-from alone passes" 0 gha '          cache-from: type=gha,scope=x'
expect "gha cache: a quoted cache-to fails" 1 gha '          cache-to: "type=gha,mode=max"'
expect "gha cache: a quoted key fails" 1 gha '          "cache-to": type=gha'
expect "gha cache: a block cache-to fails" 1 gha '          cache-to: |
            type=registry,ref=r:c
            type=gha,scope=x,mode=max
          push: true'
expect "gha cache: a folded cache-to fails" 1 gha '          cache-to: >-
            type=gha,mode=max'
expect "gha cache: a line after the block is not part of it" 0 gha '          cache-to: |
            type=registry,ref=r:c
          cache-from: type=gha,scope=x'
expect "gha cache: a commented-out cache-to passes" 0 gha '          # cache-to: type=gha,mode=max'
expect "gha cache: the cluster-cook scope in ci.yml passes" 0 gha '          cache-to: type=gha,scope=cluster-cook,mode=max' ci.yml
gha '          cache-to: type=gha,scope=cluster-cook,mode=max' ci.yml > "$WORK/gha.out" 2>&1 || true
expect "gha cache: a passed exception is named in the output" 0 grep -q '^allowed: .*ci.yml:1:.*scope=cluster-cook' "$WORK/gha.out"
expect "gha cache: the cluster-cook scope in any other workflow fails" 1 gha '          cache-to: type=gha,scope=cluster-cook,mode=max' docker-publish.yml
expect "gha cache: a scope that only starts like an allowed one fails" 1 gha '          cache-to: type=gha,scope=cluster-cook-2,mode=max' ci.yml
expect "gha cache: a flow mapping fails" 1 gha "        with: {context: ., cache-to: 'type=gha,mode=max'}"
expect "gha cache: a flow mapping with gha in cache-from alone passes" 0 gha '        with: {cache-to: type=registry, cache-from: type=gha}'
expect "gha cache: a local exporter whose path holds type=gha passes" 0 gha '          cache-to: type=local,dest=/tmp/type=gha'
expect "gha cache: a registry tag ending in type=gha passes" 0 gha '          cache-to: type=registry,ref=ghcr.io/example/cache:type=gha'
expect "gha cache: type=gha after another attribute fails" 1 gha '          cache-to: mode=max,type=gha'
expect "gha cache: a .yaml file is checked too" 1 gha '      cache-to: type=gha' w.yaml
expect "gha cache: a missing directory fails" 1 "$ROOT/scripts/ci-check-no-gha-cache-to.sh" "$WORK/no-such-directory"
rm -rf "$WORK/gha-empty" && mkdir "$WORK/gha-empty"
expect "gha cache: a directory with no workflow fails" 1 "$ROOT/scripts/ci-check-no-gha-cache-to.sh" "$WORK/gha-empty"

# ── ci-check-self-hosted-triggers.sh (S25d) ─────────────────────────────────
# A pull_request_target run can be started by anyone; it must never reach the
# self hosted runner ks-amd64.

sht() { # sht <workflow text> [file name]: the check run on a directory holding it
  rm -rf "$WORK/sht" && mkdir "$WORK/sht" && printf '%s\n' "$1" > "$WORK/sht/${2:-w.yml}"
  "$ROOT/scripts/ci-check-self-hosted-triggers.sh" "$WORK/sht"
}
expect "self hosted: the repository's workflows pass" 0 "$ROOT/scripts/ci-check-self-hosted-triggers.sh"
expect "self hosted: pull_request_target with runs-on ks-amd64 fails" 1 sht 'on:
  pull_request_target:
    branches: [main]
jobs:
  build:
    runs-on: ks-amd64
    steps:
      - run: make'
sht 'on:
  pull_request_target:
jobs:
  build:
    runs-on: ks-amd64' > "$WORK/sht.out" 2>&1 || true
expect "self hosted: the failure names the file and both lines" 0 grep -q '^::error file=.*/w.yml,line=5::.*pull_request_target (line 2)' "$WORK/sht.out"
expect "self hosted: ks-amd64 in an expression fails" 1 sht "on: pull_request_target
jobs:
  b:
    runs-on: \${{ github.actor == 'x' && 'ks-amd64' || 'ubuntu-latest' }}"
expect "self hosted: a flow sequence trigger fails" 1 sht 'on: [push, pull_request_target]
jobs:
  b:
    runs-on: ks-amd64'
expect "self hosted: a list trigger fails" 1 sht 'on:
  - push
  - "pull_request_target"
jobs:
  b:
    runs-on: [self-hosted, ks-amd64]'
expect "self hosted: ks-amd64 in a comment of such a workflow fails" 1 sht 'on: pull_request_target
jobs:
  b:
    # not on ks-amd64
    runs-on: ubuntu-latest'
expect "self hosted: a .yaml file is checked too" 1 sht 'on: pull_request_target
jobs: {b: {runs-on: ks-amd64}}' w.yaml
expect "self hosted: ks-amd64 on pull_request passes" 0 sht 'on:
  pull_request:
jobs:
  b:
    runs-on: ks-amd64'
expect "self hosted: pull_request_target without ks-amd64 passes" 0 sht 'on: pull_request_target
jobs:
  b:
    runs-on: ubuntu-latest'
expect "self hosted: pull_request_target in a comment only passes" 0 sht '# never pull_request_target here
on: push
jobs:
  b:
    runs-on: ks-amd64  # pull_request_target would be refused'
rm -rf "$WORK/sht2" && mkdir "$WORK/sht2"
printf 'on: pull_request_target\njobs: {b: {runs-on: ubuntu-latest}}\n' > "$WORK/sht2/a.yml"
printf 'on: push\njobs: {b: {runs-on: ks-amd64}}\n' > "$WORK/sht2/b.yml"
expect "self hosted: the trigger and the runner in two files pass" 0 "$ROOT/scripts/ci-check-self-hosted-triggers.sh" "$WORK/sht2"
expect "self hosted: a missing directory fails" 1 "$ROOT/scripts/ci-check-self-hosted-triggers.sh" "$WORK/no-such-directory"
rm -rf "$WORK/sht-empty" && mkdir "$WORK/sht-empty"
expect "self hosted: a directory with no workflow fails" 1 "$ROOT/scripts/ci-check-self-hosted-triggers.sh" "$WORK/sht-empty"

# ── ci-check-image-contents.sh (B412) ───────────────────────────────────────
# A stub docker: `image inspect` answers a size or the image's user (or fails
# for a missing image), and `run` runs the in-image check under sh with /app,
# /data and /shared rewritten to a made-up tree, so each requirement can be taken
# away in turn. The tree's path has a space in it, so the rewrite must quote it.
# Whoever runs this owns the whole tree, so what is root's in the image is told
# apart by a stand-in for `[ -O ]`, and a shipped directory by being read only.
# Whether a file can be written is read from its mode, because root can write them
# all. `run` with a volume is the server on one of root's.

mkdir -p "$WORK/img/bin"
cat > "$WORK/img/bin/docker" <<'STUB'
#!/usr/bin/env bash
case "$1 $2" in
  "image inspect")
    [ "${IMG_MISSING:-0}" = 1 ] && exit 1
    case "$4" in *User*) echo "${IMG_USER-10001:10001}" ;; *) echo 104857600 ;; esac
    exit 0 ;;
esac
if [ "$3" != --entrypoint ]; then
  case "$*" in
    *"/shared/pagefind:mode=700"*) chown="-R 10001:10001 /shared/pagefind" volume=closed ;;
    *"--tmpfs /shared:"*) chown="10001:10001 /shared" volume=around ;;
    *) chown="-R 10001:10001 /app/uploads" volume=uploads ;;
  esac
  if [ "${IMG_STARTS:-}" = "$volume" ]; then exit 0; fi
  if [ "${IMG_SILENT:-}" = "$volume" ]; then echo "Permission denied"; else echo "  chown $chown"; fi
  exit 1
fi
# run --rm --entrypoint sh <image> -c <script>
script=${!#}
script=${script//\/app\//\"\$IMG_ROOT\"/}
script=${script//\/data\//\"\$IMG_ROOT\"/data/}
script=${script//\/shared/\"\$IMG_ROOT\"/shared}
script=${script//\[ -w \"\$f\" \]/[ -n \"\$(find \"\$f\" -prune -perm -200)\" ]}
script=${script//\[ -O \"\$f\" \]/[ \"\$f\" = \"\$IMG_OWNED\" ]}
# macOS find has no -readable.
script=${script//! -readable/! -perm -400}
exec sh -c "$script"
STUB
chmod +x "$WORK/img/bin/docker"
img_tree() {
  local p app="$WORK/img/with space/app"
  [ ! -d "$app" ] || chmod -R u+rwX "$app"
  rm -rf "$app"
  mkdir -p "$app/uploads" "$app/static/pagefind" "$app/static/css" "$app/config" \
    "$app/data/uploads" "$app/data/pagefind" "$app/shared" "$app/templates" "$app/themes" "$app/plugins"
  for p in trovato_field_access_ref trovato_mail_postmark; do
    mkdir -p "$WORK/img/with space/app/plugins/$p"
    touch "$WORK/img/with space/app/plugins/$p/$p.wasm" "$WORK/img/with space/app/plugins/$p/$p.info.toml"
  done
  touch "$app/trovato"
}
# The shipped files read only, as they are to the image's user. What it may not
# rename is so because of the sticky bit, which the stub shows as a directory
# that is not there.
img_ship() {
  local app="$WORK/img/with space/app"
  rm -rf "$app/static/css"
  chmod a-w "$app/trovato" "$app/templates" "$app/themes" "$app/plugins"
}
img() { DOCKER="$WORK/img/bin/docker" IMG_ROOT="$WORK/img/with space/app" "$ROOT/scripts/ci-check-image-contents.sh" "$@"; }
img_tree; img_ship
expect "image: a complete image passes" 0 img x:local
has "image: and its size is printed" "$WORK/out" "image x:local: 104857600 bytes (100 MiB)"
expect "image: no image argument fails" 1 img
IMG_MISSING=1 expect "image: a missing image fails" 1 img x:local
img_tree; rm "$WORK/img/with space/app/plugins/trovato_field_access_ref/trovato_field_access_ref.wasm"; img_ship
expect "image: no field access module fails" 1 img x:local
has "image: and names it" "$WORK/out" "missing: $WORK/img/with space/app/plugins/trovato_field_access_ref/trovato_field_access_ref.wasm"
img_tree; rm "$WORK/img/with space/app/plugins/trovato_field_access_ref/trovato_field_access_ref.info.toml"; img_ship
expect "image: no field access manifest fails" 1 img x:local
img_tree; rm "$WORK/img/with space/app/plugins/trovato_mail_postmark/trovato_mail_postmark.wasm"; img_ship
expect "image: no Postmark module fails" 1 img x:local
has "image: and names it" "$WORK/out" "missing: $WORK/img/with space/app/plugins/trovato_mail_postmark/trovato_mail_postmark.wasm"
img_tree; rm "$WORK/img/with space/app/plugins/trovato_mail_postmark/trovato_mail_postmark.info.toml"; img_ship
expect "image: no Postmark manifest fails" 1 img x:local
img_tree; img_ship
has "image: its user is printed" <(img x:local) "image x:local runs as user 10001:10001"
IMG_USER="" expect "image: one with no user fails" 1 img x:local
has "image: and says it would run as root" "$WORK/out" "::error::image x:local runs as 'root, because it names no user': the Dockerfile must end with USER 10001:10001"
for u in root 0 0:0 root:root 00:10001; do
  IMG_USER=$u expect "image: user $u fails" 1 img x:local
done
IMG_USER=trovato expect "image: a user by name fails, Kubernetes cannot check it" 1 img x:local
IMG_OWNED="$WORK/img/with space/app/plugins" expect "image: plugins that are the server's own fail" 1 img x:local
has "image: and are named" "$WORK/out" "the server could change it: $WORK/img/with space/app/plugins"
chmod u+w "$WORK/img/with space/app/trovato"
expect "image: a program the server can write fails" 1 img x:local
img_tree; rmdir "$WORK/img/with space/app/static/pagefind"; img_ship
expect "image: no directory for the search index fails" 1 img x:local
has "image: and names it" "$WORK/out" "not writable, and the server writes it: $WORK/img/with space/app/static/pagefind"
img_tree; touch "$WORK/img/with space/app/templates/page.html"; chmod 0 "$WORK/img/with space/app/templates/page.html"; img_ship
expect "image: a template nobody can read fails" 1 img x:local
img_tree; img_ship; mkdir "$WORK/img/with space/app/static/css"; chmod a-w "$WORK/img/with space/app/static/css"
expect "image: shipped files the server could replace fail" 1 img x:local
img_tree; img_ship
for volume in uploads around closed; do
  IMG_STARTS=$volume expect "image: starting on a volume of root's fails ($volume)" 1 img x:local
  IMG_SILENT=$volume expect "image: a refusal without the chown fails ($volume)" 1 img x:local
  has "image: and prints what it said ($volume)" "$WORK/out" "Permission denied"
done
chmod -R u+rwX "$WORK/img/with space/app"

# ── docs/deployment/container-user.md ────────────────────────────────────────
# The command that opens a volume's directories while servers run: it has to fail
# when one could not be changed, or a rollout goes on with directories closed.
# Run as the page has it, on a small tree, with a stand-in chown and chmod.
HANDOVER="$ROOT/docs/deployment/container-user.md"
mkdir -p "$WORK/hand/bin" "$WORK/hand/shared/one" "$WORK/hand/shared/two/three"
for c in chown chmod; do
  printf '#!/bin/sh\necho "%s $*" >> "$HAND_LOG"\n[ "$HAND_FAIL" != %s ]\n' "$c" "$c" > "$WORK/hand/bin/$c"
  chmod +x "$WORK/hand/bin/$c"
done
HAND_CMD=$(sed -nE 's/^ *(find \/shared .*)$/\1/p' "$HANDOVER")
hand() { : > "$WORK/hand/log"; (cd "$WORK/hand" && HAND_LOG="$WORK/hand/log" HAND_FAIL="${1:-}" PATH="$WORK/hand/bin:$PATH" sh -c "${HAND_CMD//\/shared/shared}"); }
expect "handover: the command on the page runs" 0 hand
expect "handover: one chown and one chmod, however many directories" 0 test "$(cut -d' ' -f1 "$WORK/hand/log" | sort | tr '\n' ' ')" = "chmod chown "
expect "handover: every directory is in both" 0 test "$(grep -c 'shared.*shared/one' "$WORK/hand/log")" = 2
expect "handover: a directory that keeps its owner fails" 1 hand chown
expect "handover: one that keeps its mode fails" 1 hand chmod
# The Job's list of arguments is the same command.
HAND_JOB=$(sed -n '/command: \["find"/,/\]/p' "$HANDOVER" | tr -d '\n' | sed -e 's/^ *command: \[//' -e 's/\]$//' -e 's/, */ /g' -e 's/"//g')
expect "handover: the Kubernetes Job runs the same command" 0 test "$HAND_JOB" = "$HAND_CMD"
# A service behind a profile, as `trovato` in docker-compose.yml, stays down
# unless it is named.
expect "handover: compose starts the service it stopped" 1 grep -nE '^ *docker compose up -d *$' "$HANDOVER"

# ── the Cluster job's image (B575by) ─────────────────────────────────────────
# ci-cluster-source.sh: `prebuilt` only when everything says so, and an error
# that names the job when what it takes from was not built.

# source_is <name> <release|prebuilt> <event> <changes> <wanted> <image> <kernel> <tests>
source_is() {
  local name=$1 want=$2; shift 2
  : > "$WORK/source"
  if GITHUB_OUTPUT="$WORK/source" "$ROOT/scripts/ci-cluster-source.sh" "$@" > "$WORK/out" 2>&1 && [ "$(cat "$WORK/source")" = "source=$want" ]; then
    pass "cluster source: $name"
  else
    fail "cluster source: $name"; sed 's/^/     /' "$WORK/out"
  fi
}
# source_fails <name> <text of the error> <the six arguments>
source_fails() {
  local name=$1 text=$2 got=0; shift 2
  : > "$WORK/source"
  GITHUB_OUTPUT="$WORK/source" "$ROOT/scripts/ci-cluster-source.sh" "$@" > "$WORK/out" 2>&1 || got=$?
  if [ "$got" = 1 ] && grep -q "^::error::.*$text" "$WORK/out" && [ ! -s "$WORK/source" ]; then
    pass "cluster source: $name"
  else
    fail "cluster source: $name (exit $got)"; sed 's/^/     /' "$WORK/out"
  fi
}
source_is "an ordinary pull request tests what the run built" prebuilt pull_request success false skipped success success
source_is "a pull request the image build reads tests the release image" release pull_request success true success success success
source_is "a changes job that failed tests the release image" release pull_request failure "" success success success
source_is "main tests the release image" release push skipped "" success success success
source_is "a dispatched run tests the release image" release workflow_dispatch skipped "" success success success
source_is "the release image needs no other kernel" release push skipped "" success failure success
source_fails "a kernel that failed to build fails, naming its job" "Accessibility kernel.* ended failure" pull_request success false skipped failure success
source_fails "a kernel job that was cancelled fails" "Accessibility kernel.* ended cancelled" pull_request success false skipped cancelled success
source_fails "a failed Build tests fails, naming it" "Build tests.* ended failure" pull_request success false skipped success failure
source_fails "a failed Build tests fails the release image too" "Build tests.* ended failure" push skipped "" success success failure
source_fails "a release image that failed to build fails, naming its job" "Cluster image.* ended failure" pull_request success true failure success success
source_fails "main never tests another image" "the release image was not built" push skipped "" skipped success success
source_fails "main never does, whatever the answer" "the release image was not built" push success false skipped success success
source_fails "a skip nothing asked for fails" "the release image was not built" pull_request success true skipped success success
source_fails "a skip after a failed changes job fails" "the release image was not built" pull_request failure false skipped success success
source_fails "a missing result fails" "Cluster image.* ended with no result" pull_request success false "" success success
expect "cluster source: a missing argument fails" 1 "$ROOT/scripts/ci-cluster-source.sh" pull_request success false skipped success

# ci-image-plugins.sh reads the Dockerfile's own list.
"$ROOT/scripts/ci-image-plugins.sh" --list > "$WORK/image-plugins"
has "image plugins: the Dockerfile's list is read" "$WORK/image-plugins" trovato_mail_postmark
has "image plugins: to its last line" "$WORK/image-plugins" trovato_field_access_ref
missing=$(while read -r p; do [ -f "$ROOT/plugins/$p/Cargo.toml" ] || echo "$p"; done < "$WORK/image-plugins")
if [ -z "$missing" ]; then pass "image plugins: each is a crate under plugins/"; else fail "image plugins: each is a crate under plugins/: $missing"; fi
printf 'FROM x AS builder\nRUN cargo build --release --bin trovato\n' > "$WORK/no-plugins"
# Any other spelling of the build fails: a plugin passed over would be missing
# from the test image alone.
sed 's/-p goose /--package goose /' "$ROOT/Dockerfile" > "$WORK/plugins-long"
sed 's/-p goose /-pgoose /' "$ROOT/Dockerfile" > "$WORK/plugins-joined"
sed 's/-p goose /--package=goose /' "$ROOT/Dockerfile" > "$WORK/plugins-equals"
sed 's/^RUN cargo build --target wasm32-wasip1/RUN cd . \&\& cargo build --target wasm32-wasip1/' "$ROOT/Dockerfile" > "$WORK/plugins-shell"
{ cat "$ROOT/Dockerfile"; echo 'RUN cargo build --target=wasm32-wasip1 --release --workspace'; } > "$WORK/plugins-second"
for f in long joined equals shell second; do
  if cmp -s "$ROOT/Dockerfile" "$WORK/plugins-$f"; then fail "image plugins: the $f case changes the Dockerfile"; fi
  expect "image plugins: a build spelled another way fails ($f)" 1 env DOCKERFILE="$WORK/plugins-$f" "$ROOT/scripts/ci-image-plugins.sh" --list
done
expect "image plugins: a Dockerfile with no such build fails" 1 env DOCKERFILE="$WORK/no-plugins" "$ROOT/scripts/ci-image-plugins.sh" --list

# ci-cluster-image.sh, in a small repository of its own, with a stub docker
# that keeps the directory given as the `builder` stage.
CI="$WORK/cluster image"
mkdir -p "$CI/repo/scripts" "$CI/repo/tests/theme-a11y/scripts" "$CI/repo/plugins/one/migrations" "$CI/repo/plugins/two" "$CI/bin" "$CI/made/debug"
cp "$ROOT/scripts/ci-cluster-image.sh" "$ROOT/scripts/ci-image-plugins.sh" "$CI/repo/scripts/"
cp "$ROOT/tests/theme-a11y/scripts/unpack-kernel.sh" "$CI/repo/tests/theme-a11y/scripts/"
cat > "$CI/repo/Dockerfile" <<'DOCKER'
FROM rust@sha256:1 AS builder
RUN cargo build --target wasm32-wasip1 --release \
    -p one \
    -p two
FROM debian@sha256:2 AS runtime-base
FROM runtime-base
DOCKER
echo m > "$CI/repo/plugins/one/one.info.toml"; echo s > "$CI/repo/plugins/one/migrations/1.sql"; echo m > "$CI/repo/plugins/two/two.info.toml"
printf 'target/\n*.wasm\n' > "$CI/repo/.gitignore"
ci_git() { git -C "$CI/repo" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false -c core.hooksPath=/dev/null "$@"; }
ci_git init -q; ci_git add .; ci_git commit -q -m one
cat > "$CI/bin/docker" <<'STUB'
#!/usr/bin/env bash
echo "docker $*" >> "$STUB_LOG"
[ "$1" = run ] && exit "${KERNEL_EXIT:-0}"
while [ "$#" -gt 0 ]; do
  case "$1" in builder=*) cp -R "${1#builder=}/." "$STUB_KEPT" ;; esac
  shift
done
STUB
chmod +x "$CI/bin/docker"
# handed_over <commit the kernel says> <plugin>...: the two archives.
handed_over() {
  local commit=$1 p; shift
  rm -rf "$CI/kept" "$CI/log" "$CI/made/w" "$CI/repo/target"; mkdir -p "$CI/kept" "$CI/made/w"
  : > "$CI/log"
  printf '#!/bin/sh\n' > "$CI/made/debug/trovato"; chmod +x "$CI/made/debug/trovato"
  echo "$commit" > "$CI/made/debug/trovato.commit"
  tar -C "$CI/made/debug" -cf - trovato trovato.commit | zstd -q -f -o "$CI/kernel.tar.zst"
  for p in "$@"; do echo "$p" > "$CI/made/w/$p.wasm"; done
  (cd "$CI/made/w" && tar -cf "$CI/plugins.tar" -- *)
}
cluster_image() {
  STUB_LOG="$CI/log" STUB_KEPT="$CI/kept" DOCKER="$CI/bin/docker" BASE_REGISTRY=mirror RUNTIME_BASE="${BASE:-ubuntu@sha256:3}" \
    "$CI/repo/scripts/ci-cluster-image.sh" "$CI/kernel.tar.zst" "$CI/plugins.tar" x:local
}
# not_built: the case before stopped, saying `$1`, before it built an image.
not_built() {
  if grep -q "^::error::.*$1" "$WORK/out" && [ ! -s "$CI/log" ]; then pass "cluster image: and says so, building nothing"; else fail "cluster image: and says so, building nothing"; sed 's/^/     /' "$WORK/out" "$CI/log"; fi
}
here=$(ci_git rev-parse HEAD)
handed_over "$here" one two
expect "cluster image: this commit's kernel and plugins are assembled" 0 cluster_image
kept="$CI/kept/usr/src/trovato"
if [ -x "$kept/target/release/trovato" ] && [ -f "$kept/target/wasm32-wasip1/release/one.wasm" ] && [ -f "$kept/target/wasm32-wasip1/release/two.wasm" ] \
  && [ -f "$kept/plugins/one/migrations/1.sql" ] && [ -f "$kept/plugins/two/two.info.toml" ]; then
  pass "cluster image: laid out as the builder stage leaves them"
else
  fail "cluster image: laid out as the builder stage leaves them"; find "$CI/kept" | sed 's/^/     /'
fi
if grep -q -- "--build-context runtime-base=docker-image://ubuntu@sha256:3 " "$CI/log"; then pass "cluster image: on the base it is given"; else fail "cluster image: on the base it is given"; cat "$CI/log"; fi
handed_over "$here" one two
KERNEL_EXIT=1 expect "cluster image: a kernel that does not start fails" 1 cluster_image
if grep -q '^::error::.*does not start' "$WORK/out"; then pass "cluster image: and says what to move"; else fail "cluster image: and says what to move"; fi
handed_over 0123456789012345678901234567890123456789 one two
expect "cluster image: a kernel from another commit fails" 1 cluster_image
not_built "was built from 0123456789012345678901234567890123456789, not $here"
handed_over "$here" one two; rm "$CI/kernel.tar.zst"
expect "cluster image: a missing kernel fails" 1 cluster_image
not_built "kernel.tar.zst is missing"
handed_over "$here" one two; rm "$CI/plugins.tar"
expect "cluster image: missing plugins fail" 1 cluster_image
not_built "plugins.tar is missing"
handed_over "$here" one
expect "cluster image: a plugin the Dockerfile builds and the run did not fails" 1 cluster_image
not_built "not the ones the Dockerfile builds"
handed_over "$here" one two three
expect "cluster image: a plugin the Dockerfile does not build fails" 1 cluster_image
not_built "not the ones the Dockerfile builds"
handed_over "$here" one two
BASE=ubuntu:26.04 expect "cluster image: a base with no digest fails" 1 cluster_image
not_built "not pinned by digest"
sed 's/ AS builder$/ AS build/' "$CI/repo/Dockerfile" > "$CI/renamed"; cp "$CI/renamed" "$CI/repo/Dockerfile"
expect "cluster image: a Dockerfile whose builder stage was renamed fails" 1 cluster_image
not_built "no stage named builder"

# ── ci-pack-prebuilt.sh's extra files (B575by) ───────────────────────────────
mkdir -p "$WORK/pack/t"; echo x > "$WORK/pack/t/exe"; echo j > "$WORK/pack/t/a.json"
pack() { (cd "$WORK/pack" && echo "test p t $PWD/t/exe $PWD" > t/m.txt && "$ROOT/scripts/ci-pack-prebuilt.sh" t/m.txt "$WORK/pack/out.tar.zst" "$@" && zstd -d -q -c out.tar.zst | tar -tf - > "$WORK/packed"); }
expect "pack: a manifest's programs and an extra file are packed" 0 pack t/a.json
has "pack: the extra file is in it" "$WORK/packed" t/a.json
has "pack: and the program" "$WORK/packed" t/exe
expect "pack: a missing extra file fails" 1 pack t/no.json

# ── the hand over and ci-slow-build.sh (B575cc) ──────────────────────────────
# Build tests packs with a 2 GB window, and zstd refuses to unpack without the
# same one: every job that downloads the artifact must unpack it with
# ci-unpack-prebuilt.sh, and no line may touch the tarball in another way.
hand_over() { # hand_over <workflows directory>
  local n
  n=$(awk '
    function bad(what) { print FILENAME ":" FNR ": " what; wrong = 1 }
    function job_ends() { if (waiting) { print waiting ": downloads the tests and does not unpack them with ci-unpack-prebuilt.sh"; wrong = 1 } waiting = "" }
    FNR == 1 { job_ends(); download = 0 }
    /^ *#/ { next }
    /^  [A-Za-z0-9_-]+:/ { job_ends() }
    /^ *- / { download = 0 }
    /uses: *actions\/download-artifact@/ { download = 1 }
    download && /pattern:/ && /prebuilt/ { bad("downloads the tests by a pattern"); next }
    !/prebuilt-tests([^-A-Za-z0-9]|$)/ { next }
    /^ *name: prebuilt-tests$/ { if (download) { job_ends(); waiting = FILENAME ":" FNR; downloads++ } next }
    /^( *(- )?run:)? *\.\/scripts\/ci-unpack-prebuilt\.sh "\$RUNNER_TEMP\/prebuilt-tests\.tar\.zst"$/ { waiting = ""; next }
    /^ *tar -cf - .*\| zstd .* --long=31 .* -o "\$RUNNER_TEMP\/prebuilt-tests\.tar\.zst"$/ { packs++; next }
    /^ *echo "packed .*prebuilt-tests\.tar\.zst/ { next }
    /^ *path: \$\{\{ runner\.temp \}\}\/prebuilt-tests\.tar\.zst$/ { next }
    /artifacts\?name=prebuilt-tests/ { next }
    { bad("touches the tests in a way this check does not know: " $0) }
    END { job_ends(); if (!wrong) print downloads + 0, packs + 0; exit wrong }' "$1"/*.yml) || { printf '%s\n' "$n"; return 1; }
  echo "$n"
  # Test, Rollback and the Flake gate read what Build tests packs.
  [ "${n% *}" -ge 3 ] && [ "${n#* }" -eq 1 ]
}
expect "hand over: every job unpacks the tests as they were packed" 0 hand_over "$ROOT/.github/workflows"
hand_over_with() { # hand_over_with <a job's steps>: the workflows and one more
  rm -rf "$WORK/wf"; mkdir "$WORK/wf"; cp "$ROOT"/.github/workflows/*.yml "$WORK/wf/"
  printf 'jobs:\n  new:\n    steps:\n%s\n' "$1" > "$WORK/wf/new.yml"
  hand_over "$WORK/wf"
}
DOWNLOAD='      - uses: actions/download-artifact@v4
        with:
          name: prebuilt-tests
          path: ${{ runner.temp }}'
expect "hand over: a new job that unpacks with the script passes" 0 hand_over_with "$DOWNLOAD
      - run: ./scripts/ci-unpack-prebuilt.sh \"\$RUNNER_TEMP/prebuilt-tests.tar.zst\""
expect "hand over: one that never unpacks fails" 1 hand_over_with "$DOWNLOAD"
expect "hand over: one with tar --zstd fails" 1 hand_over_with "$DOWNLOAD
      - run: tar --zstd -xf \"\$RUNNER_TEMP/prebuilt-tests.tar.zst\""
expect "hand over: one with the path in a variable fails" 1 hand_over_with "$DOWNLOAD
      - run: |
          t=\$RUNNER_TEMP/prebuilt-tests.tar.zst
          zstd -d -c \"\$t\" | tar -xf -"
expect "hand over: one that finds the file by a glob fails" 1 hand_over_with "$DOWNLOAD
      - run: zstd -dc \"\$RUNNER_TEMP\"/*.tar.zst | tar -xf -"
expect "hand over: one that downloads by a pattern fails" 1 hand_over_with "      - uses: actions/download-artifact@v4
        with:
          pattern: prebuilt-*"

# And the script unpacks what the workflow's own zstd settings pack.
mkdir -p "$WORK/hand/in/target" "$WORK/hand/out"
echo binary > "$WORK/hand/in/target/exe"; chmod +x "$WORK/hand/in/target/exe"
SETTINGS=$(sed -n 's/.*| zstd \(.*\) -o "$RUNNER_TEMP\/prebuilt-tests\.tar\.zst"$/\1/p' "$ROOT/.github/workflows/ci.yml")
# shellcheck disable=SC2086 # the settings are several words
tar -C "$WORK/hand/in" -cf - target | zstd $SETTINGS -f -o "$WORK/hand/t.tar.zst"
unpack() { (cd "$WORK/hand/out" && "$ROOT/scripts/ci-unpack-prebuilt.sh" "$1"); }
expect "unpack: the workflow's tarball" 0 unpack "$WORK/hand/t.tar.zst"
if [ -x "$WORK/hand/out/target/exe" ] && [ -d "$WORK/hand/out/target/tmp" ] && [ ! -e "$WORK/hand/t.tar.zst" ]; then pass "unpack: programs keep their mode, target/tmp is there, the tarball is gone"; else fail "unpack: programs keep their mode, target/tmp is there, the tarball is gone"; fi
echo "no tarball" > "$WORK/hand/bad.tar.zst"
expect "unpack: a broken tarball fails" 1 unpack "$WORK/hand/bad.tar.zst"

cat > "$WORK/timing.html" <<'HTML'
<script>
const UNIT_DATA = [
  {"i": 0, "name": "small", "target": "", "start": 0.1, "duration": 2.4, "sections": [["frontend", {"start": 0.0, "end": 1.0}], ["codegen", {"start": 1.0, "end": 2.4}]]},
  {"i": 1, "name": "kernel", "target": "", "start": 3.0, "duration": 410.2, "sections": [["frontend", {"start": 0.0, "end": 300.6}], ["codegen", {"start": 300.6, "end": 410.2}]]},
  {"i": 2, "name": "kernel", "target": " bundle \"test\" (test)", "start": 303.6, "duration": 250.0, "sections": null}
];
const CONCURRENCY_DATA = [];
</script>
HTML
expect "slow build: over the limit is not a failure" 0 "$ROOT/scripts/ci-slow-build.sh" 700 600 "$WORK/timing.html"
if grep -qF "Slowest parts: kernel 410 s from second 3 (301 s before its dependents start); kernel bundle" "$WORK/out"; then pass "slow build: it is a warning that names the slowest part first"; else fail "slow build: it is a warning that names the slowest part first"; cat "$WORK/out"; fi
expect "slow build: inside the limit" 0 "$ROOT/scripts/ci-slow-build.sh" 600 600 "$WORK/timing.html"
if grep -q '::warning' "$WORK/out"; then fail "slow build: warns of nothing"; else pass "slow build: warns of nothing"; fi
expect "slow build: a report that cannot be read is not a failure" 0 "$ROOT/scripts/ci-slow-build.sh" 700 600 "$WORK/no-such.html"
if grep -qF "could not be read" "$WORK/out"; then pass "slow build: and still a warning"; else fail "slow build: and still a warning"; cat "$WORK/out"; fi
# The report as the pinned Cargo writes it, of a library and a program on it:
# what a toolchain bump may change under the script.
mkdir -p "$WORK/timed/src"
cp "$ROOT/rust-toolchain.toml" "$WORK/timed/"
printf '[package]\nname = "timed"\nversion = "0.0.0"\nedition = "2024"\n[workspace]\n' > "$WORK/timed/Cargo.toml"
echo 'pub fn one() -> u8 { 1 }' > "$WORK/timed/src/lib.rs"
echo 'fn main() { println!("{}", timed::one()); }' > "$WORK/timed/src/main.rs"
timed() { (cd "$WORK/timed" && CARGO_TARGET_DIR="$WORK/timed/target" cargo build --offline --timings); }
expect "slow build: the pinned Cargo writes a report" 0 timed
expect "slow build: and the script takes it" 0 "$ROOT/scripts/ci-slow-build.sh" 700 600 "$WORK/timed/target/cargo-timings/cargo-timing.html"
if grep -qE 'Slowest parts: .*timed [0-9]+ s from second [0-9]+ \([0-9]+ s before its dependents start\)' "$WORK/out" && grep -qF 'timed timed "bin"' "$WORK/out"; then pass "slow build: it reads the library, its front end and the program from it"; else fail "slow build: it reads the library, its front end and the program from it"; cat "$WORK/out"; fi

# ── the Rollback job (B575by) ────────────────────────────────────────────────
# ci-rollback-test.sh against a stand-in for the bundle: it must be run on the
# one test by its exact name, and pass only with the evidence in its output.
RB="$WORK/rollback"
mkdir -p "$RB/kernel"
cat > "$RB/bundle" <<'STUB'
#!/usr/bin/env bash
echo "$* in $PWD" > "$RB_ARGS"
cat "$RB_SAYS"
exit "${RB_EXIT:-0}"
STUB
chmod +x "$RB/bundle"
printf 'bundle %s\nmodule other_test /no/such\nmodule zero_downtime_test %s\n' "$RB/bundle" "$RB/bundle" > "$RB/manifest"
rollback() { # rollback <what the test prints>
  printf '%s\n' "$1" > "$RB/says"
  RB_ARGS="$RB/args" RB_SAYS="$RB/says" KERNEL_DIR="$RB/kernel" TROVATO_PREVIOUS_BIN="${PREVIOUS:-$RB/bundle}" \
    "$ROOT/scripts/ci-rollback-test.sh" "${MANIFEST:-$RB/manifest}" "$RB/log"
}
expect "rollback: the previous kernel serving and logging in passes" 0 rollback "previous binary: POST /user/login/json -> 200"
has "rollback: the one test ran, by its exact name, in the kernel's directory" "$RB/args" "--exact zero_downtime_test::previous_release_serves_on_this_schema --nocapture in $(cd "$RB/kernel" && pwd)"
expect "rollback: its refusal of a newer incompatible schema passes" 0 rollback "previous binary: refused the newer incompatible schema"
expect "rollback: a log with no evidence line fails" 1 rollback "TROVATO_PREVIOUS_BIN not set; skipping the rollback smoke test
test result: ok. 1 passed; 0 failed"
if grep -q '^::error::.*without its evidence' "$WORK/out"; then pass "rollback: and says the evidence is missing"; else fail "rollback: and says the evidence is missing"; fi
expect "rollback: a renamed test, which matches nothing, fails" 1 rollback "running 0 tests"
expect "rollback: another answer to the login fails" 1 rollback "previous binary: POST /user/login/json -> 500"
RB_EXIT=101 expect "rollback: a failed test fails, evidence or not" 1 rollback "previous binary: POST /user/login/json -> 200"
PREVIOUS="$RB/none" expect "rollback: no previous kernel fails" 1 rollback "previous binary: POST /user/login/json -> 200"
MANIFEST="$RB/none" expect "rollback: no manifest fails" 1 rollback "previous binary: POST /user/login/json -> 200"
echo "module other_test $RB/bundle" > "$RB/manifest-without"
MANIFEST="$RB/manifest-without" expect "rollback: a manifest without the target fails" 1 rollback "previous binary: POST /user/login/json -> 200"

# ci-build-previous.sh: a cached kernel of the tree's commit is used as it is,
# and anything else is built again.
mkdir -p "$RB/bin" "$RB/tree"
git -C "$RB/tree" init -q
printf '[workspace.package]\nversion = "0.1.0"\n' > "$RB/tree/Cargo.toml"
git -C "$RB/tree" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false -c core.hooksPath=/dev/null commit -q --allow-empty -m one
cat > "$RB/bin/cargo" <<'STUB'
#!/usr/bin/env bash
echo "cargo $*" >> "$RB_LOG"
[ -z "${CARGO_FAILS:-}" ] || exit 101
mkdir -p "$CARGO_TARGET_DIR/debug"; printf '#!/bin/sh\necho trovato 0.1.0\n' > "$CARGO_TARGET_DIR/debug/trovato"; chmod +x "$CARGO_TARGET_DIR/debug/trovato"
STUB
printf '#!/bin/sh\necho "strip $*" >> "$RB_LOG"\n' > "$RB/bin/strip"
chmod +x "$RB/bin/cargo" "$RB/bin/strip"
previous() { : > "$RB/calls"; RB_LOG="$RB/calls" PATH="$RB/bin:$PATH" "$ROOT/scripts/ci-build-previous.sh" "$RB/tree" "$RB/out"; }
expect "previous kernel: with nothing cached it is built" 0 previous
has "previous kernel: by the job's own command" "$RB/calls" "cargo build -p trovato-kernel --bin trovato"
has "previous kernel: and names its commit" "$RB/out/commit" "$(git -C "$RB/tree" rev-parse HEAD)"
expect "previous kernel: a cached one is used" 0 previous
if [ -s "$RB/calls" ]; then fail "previous kernel: and nothing is built"; else pass "previous kernel: and nothing is built"; fi
printf '#!/bin/sh\necho trovato 0.2.0\n' > "$RB/out/trovato"
expect "previous kernel: a cached program of another release, under the right commit, is not used" 0 previous
has "previous kernel: it is built again" "$RB/calls" "cargo build -p trovato-kernel --bin trovato"
expect "previous kernel: and what was built is" 0 "$RB/out/trovato"
has "previous kernel: the release" "$WORK/out" "trovato 0.1.0"
echo 0123 > "$RB/out/commit"
expect "previous kernel: a cached one of another commit is built again" 0 previous
has "previous kernel: from the tree" "$RB/calls" "cargo build -p trovato-kernel --bin trovato"
rm "$RB/out/commit"
CARGO_FAILS=1 expect "previous kernel: a failed build fails" 1 previous

# ── ci-coverage-shard.sh (B371) ─────────────────────────────────────────────
# A failing unit part must not keep the shard's integration targets from
# running, and either part failing fails the shard.

mkdir -p "$WORK/cov/bin"
cat > "$WORK/cov/bin/cargo" <<'STUB'
#!/usr/bin/env bash
echo "cargo $*" >> "$COV_LOG"
case "$*" in
  "llvm-cov show-env --sh")
    [ -n "${NO_ENV:-}" ] && exit 0
    echo "export LLVM_PROFILE_FILE='$CARGO_TARGET_DIR/p-%p-%32m.profraw'"
    echo "export CARGO_LLVM_COV_TARGET_DIR='$CARGO_TARGET_DIR'"
    echo "export __CARGO_LLVM_COV_RUSTC_WRAPPER_CRATE_NAMES=trovato_kernel"
    exit 0 ;;
  *nextest*) echo "unit env $LLVM_PROFILE_FILE" >> "$COV_LOG"; exit "${UNIT_EXIT:-0}" ;;
  "llvm-cov report"*)
    # REPORT=corrupt: every report fails on a corrupt profile; REPORT=once:
    # only the first. Either way a failed report leaves an lcov.info behind.
    n=$(($(cat "$COV_LOG.reports" 2> /dev/null || echo 0) + 1)); echo "$n" > "$COV_LOG.reports"
    if [ "${REPORT:-}" = corrupt ] || { [ "${REPORT:-}" = once ] && [ "$n" = 1 ]; }; then
      printf 'SF:/stale.rs\nLF:10\nLH:5\nend_of_record\n' > lcov.info
      echo "error: file header is corrupt" >&2; exit 1
    fi
    : > lcov.info ;;
esac
exit 0
STUB
cat > "$WORK/cov/shard" <<'STUB'
#!/usr/bin/env bash
echo "integration with $CARGO_TEST bundle $BUNDLE keep $KEEP_BUNDLE offsets $COVERAGE_OFFSETS" >> "$COV_LOG"
echo "integration env $LLVM_PROFILE_FILE $__CARGO_LLVM_COV_RUSTC_WRAPPER_CRATE_NAMES" >> "$COV_LOG"
[ -n "${NO_PROFILE:-}" ] || : > "$CARGO_LLVM_COV_TARGET_DIR/x-$$-$RANDOM.profraw"
exit "${INTEGRATION_EXIT:-0}"
STUB
mkdir -p "$WORK/cov/sysroot/bin"
cat > "$WORK/cov/bin/rustc" <<STUB
#!/usr/bin/env bash
echo "$WORK/cov/sysroot"
STUB
cat > "$WORK/cov/sysroot/bin/llvm-profdata" <<'STUB'
#!/usr/bin/env bash
echo "error: \$3: file header is corrupt" >&2
exit 1
STUB
chmod +x "$WORK/cov/bin/cargo" "$WORK/cov/shard" "$WORK/cov/bin/rustc" "$WORK/cov/sysroot/bin/llvm-profdata"
cov() { # cov <shard> <unit exit> <integration exit>
  rm -rf "$WORK/cov/log" "$WORK/cov/log.reports" "$WORK/cov/lcov.info" "$WORK/cov/t"
  mkdir -p "$WORK/cov/t/llvm-cov-target"
  (cd "$WORK/cov" && COV_LOG="$WORK/cov/log" PATH="$WORK/cov/bin:$PATH" SHARD=$1 CARGO_TARGET_DIR="$WORK/cov/t" \
    UNIT_EXIT=$2 INTEGRATION_EXIT=$3 CI_TEST_SHARD="$WORK/cov/shard" \
    "$ROOT/scripts/ci-coverage-shard.sh")
}
expect "coverage: a failing unit part fails the shard" 1 cov 1 1 0
has "coverage: and the integration targets still run, from the bundle" "$WORK/cov/log" "integration with cargo test bundle 1 keep 1 offsets 1"
has "coverage: they run instrumented, the bundle's crate too" "$WORK/cov/log" "integration env $WORK/cov/t/llvm-cov-target/p-%p-%32m.profraw trovato_kernel,ci_shard_bundle_1"
has "coverage: and so do the unit tests" "$WORK/cov/log" "unit env $WORK/cov/t/llvm-cov-target/p-%p-%32m.profraw"
if grep -q "llvm-cov report" "$WORK/cov/log"; then fail "coverage: no report after a failure"; else pass "coverage: no report after a failure"; fi
expect "coverage: a failing integration part fails the shard" 1 cov 2 0 1
expect "coverage: both passing writes the report" 0 cov 3 0 0
has "coverage: the report is written" "$WORK/cov/log" "cargo llvm-cov report --lcov --output-path lcov.info"
if grep -q nextest "$WORK/cov/log"; then fail "coverage: shard 3 runs no unit part"; else pass "coverage: shard 3 runs no unit part"; fi
cov_src_only() { NO_PROFILE=1 cov 3 0 0; }
cov_no_env() { NO_ENV=1 cov 3 0 0; }
expect "coverage: integration targets that write no profile fail" 1 cov_src_only
expect "coverage: no instrumentation environment fails" 1 cov_no_env
if grep -q "integration with" "$WORK/cov/log"; then fail "coverage: and runs nothing"; else pass "coverage: and runs nothing"; fi
cov_report_once() { REPORT=once cov 3 0 0; }
cov_report_corrupt() { REPORT=corrupt cov 3 0 0; }
expect "coverage: a report that passes once a corrupt profile is dropped passes" 0 cov_report_once
expect "coverage: a report that fails again fails, whatever lcov.info it leaves" 1 cov_report_corrupt
}

# watchdog_stopped <dir>: the watchdog cases leave processes behind on purpose
# and end them after each case. A run cut short between the two ends them here:
# each is a `sleep` whose pid is in a file.
watchdog_stopped() { wd_stopped "$1"; }
watchdog_stuck_stopped() { wd_stopped "$1"; }
wd_stopped() {
  local p
  for p in $(cat "$1"/wd/*.pid 2> /dev/null); do
    case "$(ps -o args= -p "$p" 2> /dev/null)" in ("sleep 6"*) kill -KILL "$p" 2> /dev/null || true ;; esac
  done
}

# What the two watchdog groups share: the command they watch, and what checks it.
# Two, because the cases nearly only wait and can do that at the same time.
watchdog_fixtures() {
# ── ci-watchdog.sh (B575f) ──────────────────────────────────────────────────
# The Coverage step's wrapper: passes the command's output and exit status
# through, notes each target's start and end, stops a command still running
# near the job limit naming its target, and never waits on a process the
# command left behind.

mkdir -p "$WORK/wd"
cat > "$WORK/wd/cmd" <<'STUB'
#!/usr/bin/env bash
echo "   Compiling trovato v1"
echo "    Finished test profile"
echo "     Running tests/quick_test.rs (target/debug/deps/quick_test-0123abcd)"
echo "test result: ok. 2 passed; 0 failed; finished in 0.01s"
echo "     Running tests/stuck_test.rs (target/debug/deps/stuck_test-0123abcd)"
echo "test stuck::waits has been running for over 60 seconds"
# LEAVE: a process left behind in the command's group. IGNORE: the command
# itself exits on TERM, leaving a child in its group and one in a group of
# its own, both ignoring TERM. ORPHAN: a process that holds the output open
# after a normal exit. Each writes its pid to <name>.pid, for the checks.
[ -z "${LEAVE:-}" ] || { sleep "$LEAVE" & echo $! > "$WD/leave.pid"; }
if [ -n "${IGNORE:-}" ]; then
  trap 'exit 0' TERM
  (trap '' TERM; exec sleep 611) & echo $! > "$WD/same.pid"
  set -m; (trap '' TERM; exec sleep 612) & echo $! > "$WD/own.pid"; set +m
fi
sleep "${HANG:-0}" & wait $!
echo "test result: ok. 1 passed; 0 failed; finished in 0.01s"
[ -z "${ORPHAN:-}" ] || { sleep 600 & echo $! > "$WD/orphan.pid"; }
exit "${RC:-0}"
STUB
chmod +x "$WORK/wd/cmd"
# A probe that hangs and ignores TERM: stands in for a `df` or `ps` stuck on
# a stalled runner.
mkdir -p "$WORK/wd/stuck"
cat > "$WORK/wd/stuck/df" <<'STUB'
#!/usr/bin/env bash
trap '' TERM
echo $$ >> "$WD/df.pid"
exec sleep 600
STUB
# And a `timeout` that bounds nothing, as on a system with none (macOS):
# only the watchdog's own limit stands between the stuck probe and the stop.
cat > "$WORK/wd/stuck/timeout" <<'STUB'
#!/usr/bin/env bash
while [ "$#" -gt 0 ] && case "$1" in -* | [0-9]*) true ;; *) false ;; esac; do shift; done
exec "$@"
STUB
chmod +x "$WORK/wd/stuck/df" "$WORK/wd/stuck/timeout"
export WD="$WORK/wd"
# gone <file>: none of the pids in the file is still running; kills any that
# is, so a failed check leaves nothing behind.
gone() {
  local p left=0
  for p in $(cat "$1" 2> /dev/null); do
    if kill -0 "$p" 2> /dev/null; then left=1; kill -KILL "$p" 2> /dev/null; fi
  done
  [ -s "$1" ] && [ "$left" = 0 ]
}
# guarded <seconds> <command...>: the command, killed and failed if it is
# still running after <seconds>, a bound far above what it needs, so a
# watchdog that hangs fails here rather than hanging the test.
guarded() {
  local secs=$1 g n=0
  shift
  set -m; "$@" & g=$!; set +m
  while kill -0 "$g" 2> /dev/null && [ "$n" -lt "$secs" ]; do sleep 1; n=$((n + 1)); done
  if kill -0 "$g" 2> /dev/null; then kill -KILL -- "-$g" 2> /dev/null; wait "$g" 2> /dev/null; echo "still running after $secs s"; return 1; fi
  wait "$g"
}
wd() { "$ROOT/scripts/ci-watchdog.sh" "$WORK/wd/cmd" > "$WORK/wd/log" 2>&1; }
}

watchdog_cases() {
watchdog_fixtures
expect "watchdog: a passing command passes" 0 wd
has "watchdog: its output passes through" "$WORK/wd/log" "test result: ok. 2 passed; 0 failed; finished in 0.01s"
if grep -q '^\[watchdog .*\] start quick_test$' "$WORK/wd/log" && grep -q '^\[watchdog .*\] end quick_test (ok, [0-9]*s)$' "$WORK/wd/log"; then
  pass "watchdog: a target's start and end are logged"
else fail "watchdog: a target's start and end are logged"; sed 's/^/     /' "$WORK/wd/log"; fi
expect "watchdog: a failing command fails with its own status" 0 env RC=3 bash -c '"$0" "$1"; [ "$?" = 3 ]' "$ROOT/scripts/ci-watchdog.sh" "$WORK/wd/cmd"
# Ten seconds before the stop, not four: the command has to have got to its hang
# by then, and on a runner busy with the other groups four were not enough (B575ca).
expect "watchdog: a hung command is stopped before the limit" 0 env HANG=600 LEAVE=613 WATCHDOG_JOB_STARTED="$(date +%s)" \
  WATCHDOG_JOB_LIMIT=14 WATCHDOG_DUMP_BEFORE=6 WATCHDOG_STOP_BEFORE=4 bash -c '"$0" "$1" > "$2" 2>&1; [ "$?" = 124 ]' \
  "$ROOT/scripts/ci-watchdog.sh" "$WORK/wd/cmd" "$WORK/wd/log"
if grep -q '^::error::the watchdog stopped this step 4 s before .*still running: target stuck_test' "$WORK/wd/log" \
  && grep -q '^\[watchdog\]   test stuck::waits has been running for over 60 seconds$' "$WORK/wd/log"; then
  pass "watchdog: and names the target and the slow test"
else fail "watchdog: and names the target and the slow test"; sed 's/^/     /' "$WORK/wd/log"; fi
expect "watchdog: and stops what the command left behind" 0 gone "$WORK/wd/leave.pid"
}

watchdog_stuck_cases() {
watchdog_fixtures
rm -f "$WORK/wd/same.pid" "$WORK/wd/own.pid"
expect "watchdog: a command that exits on TERM is stopped" 0 guarded 120 env HANG=600 IGNORE=1 WATCHDOG_JOB_STARTED="$(date +%s)" \
  WATCHDOG_JOB_LIMIT=8 WATCHDOG_DUMP_BEFORE=6 WATCHDOG_STOP_BEFORE=4 bash -c '"$0" "$1" > "$2" 2>&1; [ "$?" = 124 ]' \
  "$ROOT/scripts/ci-watchdog.sh" "$WORK/wd/cmd" "$WORK/wd/log"
expect "watchdog: and so is its child that ignores TERM" 0 gone "$WORK/wd/same.pid"
expect "watchdog: and its child in a group of its own" 0 gone "$WORK/wd/own.pid"
rm -f "$WORK/wd/df.pid"
expect "watchdog: a probe that hangs and ignores TERM does not hold the stop" 0 guarded 120 env HANG=600 PATH="$WORK/wd/stuck:$PATH" \
  WATCHDOG_LINE_LIMIT=2 WATCHDOG_DUMP_LIMIT=3 \
  WATCHDOG_JOB_STARTED="$(date +%s)" WATCHDOG_JOB_LIMIT=8 WATCHDOG_DUMP_BEFORE=6 WATCHDOG_STOP_BEFORE=4 \
  bash -c '"$0" "$1" > "$2" 2>&1; [ "$?" = 124 ]' "$ROOT/scripts/ci-watchdog.sh" "$WORK/wd/cmd" "$WORK/wd/log"
if grep -q '^\[watchdog .*\] the command exited 124' "$WORK/wd/log"; then pass "watchdog: and the end is still reported, as stopped"; else fail "watchdog: and the end is still reported, as stopped"; sed 's/^/     /' "$WORK/wd/log"; fi
expect "watchdog: and the stuck probes are killed" 0 gone "$WORK/wd/df.pid"
rm -f "$WORK/wd/orphan.pid"
expect "watchdog: a process left behind does not hold the step" 0 guarded 120 env ORPHAN=1 WATCHDOG_DRAIN=2 \
  bash -c '"$0" "$1" > "$2" 2>&1' "$ROOT/scripts/ci-watchdog.sh" "$WORK/wd/cmd" "$WORK/wd/log"
if grep -q '^\[watchdog .*\] a process the command started still holds its output open; not waiting for it$' "$WORK/wd/log"; then
  pass "watchdog: it stops waiting for it after WATCHDOG_DRAIN"
else fail "watchdog: it stops waiting for it after WATCHDOG_DRAIN"; sed 's/^/     /' "$WORK/wd/log"; fi
# The watchdog leaves a process a passing command left behind alone; the
# test cleans up its own.
gone "$WORK/wd/orphan.pid" || true
# The Coverage job's WATCHDOG_JOB_LIMIT is its timeout-minutes in seconds.
cov_limits=$(awk '/^  coverage:/ { inc = 1; next } inc && /^  [a-z]/ { inc = 0 }
  inc && /^    timeout-minutes:/ { m = $2 } inc && /^      WATCHDOG_JOB_LIMIT:/ { l = $2 }
  END { print m * 60, l }' "$ROOT/.github/workflows/ci.yml")
set -- $cov_limits
if [ "$#" = 2 ] && [ "$1" = "$2" ] && [ "$1" != 0 ]; then pass "watchdog: the Coverage job's limit matches timeout-minutes"
else fail "watchdog: the Coverage job's limit matches timeout-minutes ($cov_limits)"; fi
}

local_script_cases() {
# ── the .pot extractor (scripts/extract-pot.pl) ─────────────────────────────
# A string continued across lines is one msgid, without the continuation; a
# plugin's sentences in its `mod s` and a themed title after any status are
# extracted.
POT="$WORK/pot"
mkdir -p "$POT/crates/kernel/src" "$POT/plugins/trovato_x/src"
cat > "$POT/crates/kernel/src/a.rs" <<'RS'
fn f() {
    x.description("Starts on one line \
                   and ends on the next.");
}
RS
cat > "$POT/plugins/trovato_x/src/lib.rs" <<'RS'
mod s {
    pub const GROUPS: &str = "Kept in mod s";
}
const PLUGIN_NAME: &str = "not a sentence of the plugin's";
fn g(status: u16) {
    ApiResponse::themed_with_status(status, "Titled after a status", String::new());
}
RS
perl "$ROOT/scripts/extract-pot.pl" "$POT" > "$WORK/pot.out" 2>&1 || fail "pot: the extractor runs"
has "pot: a continued string is one msgid" "$WORK/pot.out" 'msgid "Starts on one line and ends on the next."'
has "pot: a plugin's mod s sentence" "$WORK/pot.out" 'msgid "Kept in mod s"'
has "pot: a themed title after a status that is not a number" "$WORK/pot.out" 'msgid "Titled after a status"'
if grep -qF "not a sentence" "$WORK/pot.out"; then fail "pot: a constant outside mod s is not extracted"; else pass "pot: a constant outside mod s is not extracted"; fi

# ── the Test job's step conditions (B371) ───────────────────────────────────
# From the unpacking of the prebuilt tests on (the plugin build, before
# B219), no step of the Test job may take the default `success()`
# condition, or a failing guard would skip the budget steps after it. Each
# must say `!cancelled()` (or `always()`). A job without the anchor step is
# reported, so renaming it cannot make the check pass on nothing.

default_condition_steps() { # <workflow> [<anchor step>]
  awk -v anchor="${2:-Unpack the tests}" '
    /^  test:/ { job = 1; next }
    job && /^  [a-z]/ { job = 0 }
    !job { next }
    /^      - (name|uses):/ {
      if (open && !guarded) print step
      step = $0; sub(/^      - (name|uses):[[:space:]]*/, "", step)
      open = started; guarded = 0
      if (step == anchor) started = 1
      next
    }
    open && /^        if:/ && /(!cancelled\(\)|always\(\))/ { guarded = 1 }
    END { if (open && !guarded) print step; if (!started) print "(no step named " anchor ")" }
  ' "$1"
}
default_condition_steps "$ROOT/.github/workflows/ci.yml" > "$WORK/unguarded"
if [ -s "$WORK/unguarded" ]; then
  fail "test job: every step after the plugin build has its own condition"
  sed 's/^/     unguarded: /' "$WORK/unguarded"
else
  pass "test job: every step after the plugin build has its own condition"
fi
git -C "$ROOT" show origin/main:.github/workflows/ci.yml > "$WORK/main-ci.yml" 2> /dev/null || true
if [ -s "$WORK/main-ci.yml" ] && grep -q "Run integration tests" "$WORK/main-ci.yml" \
  && ! grep -q "id: pass1" "$WORK/main-ci.yml"; then
  default_condition_steps "$WORK/main-ci.yml" "Build WASM plugins" > "$WORK/unguarded-main"
  if [ -s "$WORK/unguarded-main" ]; then pass "test job: the check finds the unguarded steps of the old workflow"; else fail "test job: the check finds the unguarded steps of the old workflow"; fi
fi

# ── test-pyramid-report.sh (B439) ───────────────────────────────────────────
# A made up workspace, its member a glob: one library unit test (in a module
# file, with a helper that reads a production function's env var, which
# must not count), a doc test and a text block that is not one, a binary
# that declares the same module (counted again, as cargo runs it again), an
# integration target that reads a file, a `[[test]]` at a path of its own,
# and a TestApp target with an end to end test, a test that reaches the app
# through a helper, one that reaches it through a chain of helpers in a
# sibling module, and a unit test beside them.
PYR="$WORK/pyr"
mkdir -p "$PYR/crates/a/src" "$PYR/crates/a/tests/common" "$PYR/crates/a/tests/helpers" \
  "$PYR/crates/a/checks" "$PYR/.config"
cat > "$PYR/Cargo.toml" <<'EOF'
[workspace]
members = [
    "crates/*", # every crate
]
EOF
cat > "$PYR/crates/a/Cargo.toml" <<'EOF'
[package]
name = "made-up"

[[bin]]
name = "made"
path = "src/main.rs"

[[test]]
name = "custom"
path = "checks/custom.rs"
EOF
cat > "$PYR/crates/a/src/lib.rs" <<'EOF'
//! A crate.
//!
//! ```
//! assert_eq!(made_up::two(), 2);
//! ```
//!
//! ```text
//! not a test
//! ```
pub mod sum;
pub fn two() -> u32 { 2 }
EOF
cat > "$PYR/crates/a/src/sum.rs" <<'EOF'
pub fn from_env() -> String {
    std::env::var("DATABASE_URL").unwrap_or_default()
}

#[cfg(test)]
mod tests {
    // "a string with { a brace" and app.request( in a comment
    #[test]
    fn adds() {
        let s = "}";
        assert_eq!(super::from_env().len() + s.len(), 1);
    }
}
EOF
cat > "$PYR/crates/a/src/main.rs" <<'EOF'
mod sum;
fn main() {}
EOF
cat > "$PYR/crates/a/checks/custom.rs" <<'EOF'
#[test]
fn counts() {
    assert_eq!(made_up::two(), 2);
}
EOF
cat > "$PYR/crates/a/tests/plain_test.rs" <<'EOF'
#[test]
fn reads_a_file() {
    let _ = std::fs::read_to_string("Cargo.toml");
}
EOF
cat > "$PYR/crates/a/tests/common/mod.rs" <<'EOF'
pub use made_up::*;
EOF
cat > "$PYR/crates/a/tests/helpers/mod.rs" <<'EOF'
use crate::common::*;

pub async fn booted() {
    inner().await;
}

async fn inner() {
    let _ = shared_app().await;
}
EOF
cat > "$PYR/crates/a/tests/app_test.rs" <<'EOF'
mod common;
mod helpers;
use common::*;

async fn app() -> &'static TestApp {
    shared_app().await
}

#[test]
fn the_page_answers() {
    run_test(async {
        let response = app()
            .await
            .request(get("/"))
            .await;
        assert_eq!(response.status(), 200);
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_is_saved() {
    let _ = app().await;
}

#[tokio::test]
async fn a_helper_in_a_sibling_module_boots_the_app() {
    helpers::booted().await;
}

#[test]
fn a_pure_helper() {
    assert_eq!(made_up::two(), 2);
}
EOF
cat > "$PYR/.config/ci-test-weights.txt" <<'EOF'
# made up
@default 10
made-up::app_test 12.5
EOF
pyramid() { ROOT="$PYR" WEIGHTS="$PYR/.config/ci-test-weights.txt" "$ROOT/scripts/test-pyramid-report.sh" "$WORK/pyr.csv"; }
expect "pyramid: the report runs on a made up tree" 0 pyramid
cp "$WORK/out" "$WORK/pyr.out"
has "pyramid: a library unit test" "$WORK/pyr.csv" "made-up,made_up,lib,sum::tests::adds,none,unit,,,,crates/a/src/sum.rs:9"
has "pyramid: the binary runs the same module again" "$WORK/pyr.csv" "made-up,made,bin,sum::tests::adds,none,unit,,,,crates/a/src/sum.rs:9"
has "pyramid: a doc test" "$WORK/pyr.csv" "made-up,made_up,doc,crates/a/src/lib.rs:3,none,unit,,,,crates/a/src/lib.rs:3"
has "pyramid: a test that reads a file is integration" "$WORK/pyr.csv" "made-up,plain_test,integration,reads_a_file,none,integration,fs,no,,crates/a/tests/plain_test.rs:2"
has "pyramid: a [[test]] at a path of its own" "$WORK/pyr.csv" "made-up,custom,integration,counts,none,unit,,no,,crates/a/checks/custom.rs:2"
has "pyramid: an end to end test, with its target's weight" "$WORK/pyr.csv" "made-up,app_test,integration,the_page_answers,http,e2e,,yes,12.5,crates/a/tests/app_test.rs:10"
has "pyramid: a TestApp reached through a helper" "$WORK/pyr.csv" "made-up,app_test,integration,a_row_is_saved,services,integration,,yes,12.5,crates/a/tests/app_test.rs:21"
has "pyramid: a TestApp reached through helpers in a sibling module" "$WORK/pyr.csv" "made-up,app_test,integration,a_helper_in_a_sibling_module_boots_the_app,services,integration,,yes,12.5,crates/a/tests/app_test.rs:26"
has "pyramid: a unit test in a TestApp target" "$WORK/pyr.csv" "made-up,app_test,integration,a_pure_helper,none,unit,,yes,12.5,crates/a/tests/app_test.rs:31"
if [ "$(wc -l < "$WORK/pyr.csv")" -eq 10 ]; then pass "pyramid: nine tests and a header, the text block left out"; else fail "pyramid: nine tests and a header, the text block left out"; sed 's/^/     /' "$WORK/pyr.csv"; fi
has "pyramid: the summary counts each scope" "$WORK/pyr.out" "$(printf '%-34s %7d %6s' 'unit' 5 ' 55.6')"
has "pyramid: the summary counts the end to end test" "$WORK/pyr.out" "$(printf '%-34s %7d %6s' 'end to end' 1 ' 11.1')"
expect "pyramid: no CSV path is an error" 1 env ROOT="$PYR" "$ROOT/scripts/test-pyramid-report.sh"

# A package with targets and no tests: zero counts and a header only CSV.
mkdir -p "$WORK/pyr0/src"
printf '[package]\nname = "empty"\n' > "$WORK/pyr0/Cargo.toml"
: > "$WORK/pyr0/src/lib.rs"
pyramid0() { ROOT="$WORK/pyr0" WEIGHTS=/dev/null "$ROOT/scripts/test-pyramid-report.sh" "$WORK/pyr0.csv"; }
expect "pyramid: a tree with no tests runs" 0 pyramid0
has "pyramid: no tests are counted" "$WORK/out" "Test pyramid census: 0 tests"
if [ "$(wc -l < "$WORK/pyr0.csv")" -eq 1 ]; then pass "pyramid: the CSV of no tests is its header"; else fail "pyramid: the CSV of no tests is its header"; fi


# ── .agents/skills/writing-trovato-plugins/scripts/docs-path.sh (B438) ───────

# Run against a cargo whose `pkgid` and `metadata` print files, as cargo
# prints them: one line. A workspace of three members: two pin trovato-sdk at
# different checkouts, the third does not depend on it. Each member's own
# dependency entry names trovato-sdk too, before the package itself.
DOCS_PATH="$ROOT/.agents/skills/writing-trovato-plugins/scripts/docs-path.sh"
QUOTED="$WORK/dp/we\"ird"
for d in one two nodocs; do mkdir -p "$WORK/dp/$d/crates/plugin-sdk"; done
mkdir -p "$WORK/dp/one/docs" "$WORK/dp/two/docs" "$QUOTED/crates/plugin-sdk" "$QUOTED/docs"
cat > "$WORK/dp/cargo" <<'EOF'
#!/bin/sh
case "$1" in
  pkgid) [ -n "$FAKE_DP_PKGID" ] || exit 101; printf '%s\n' "$FAKE_DP_PKGID" ;;
  metadata) [ -n "$FAKE_DP_METADATA" ] || exit 101; cat "$FAKE_DP_METADATA" ;;
  *) exit 99 ;;
esac
EOF
chmod +x "$WORK/dp/cargo"
# dp_member <name> <sdk id or empty> <sdk checkout, JSON escaped>: a package
dp_member() {
  if [ -n "$2" ]; then
    printf '{"name":"%s","version":"0.1.0","id":"path+file:///w/%s#0.1.0","dependencies":[{"name":"trovato-sdk","source":"git+https://example.invalid/trovato","req":"*"}],"targets":[{"kind":["cdylib"],"name":"%s","src_path":"/w/%s/src/lib.rs"}],"manifest_path":"/w/%s/Cargo.toml"}' "$1" "$1" "$1" "$1" "$1"
  else
    printf '{"name":"%s","version":"0.1.0","id":"path+file:///w/%s#0.1.0","dependencies":[],"targets":[],"manifest_path":"/w/%s/Cargo.toml"}' "$1" "$1" "$1"
  fi
}
dp_sdk() { # dp_sdk <sdk id> <checkout, JSON escaped>
  printf '{"name":"trovato-sdk","version":"0.106.0","id":"%s","dependencies":[{"name":"serde","source":"registry+https://github.com/rust-lang/crates.io-index","req":"^1"}],"targets":[{"kind":["lib"],"name":"trovato_sdk","src_path":"%s/crates/plugin-sdk/src/lib.rs"}],"manifest_path":"%s/crates/plugin-sdk/Cargo.toml"}' "$1" "$2" "$2"
}
dp_node() { # dp_node <member> <dependency ids, JSON>
  printf '{"id":"path+file:///w/%s#0.1.0","dependencies":[%s],"deps":[]}' "$1" "$2"
}
SDK1='git+https://example.invalid/trovato?rev=1111#trovato-sdk@0.106.0'
SDK2='git+https://example.invalid/trovato?rev=2222#trovato-sdk@0.106.0'
SDK3='path+file:///elsewhere/trovato-sdk#0.106.0'
SDK4='git+https://example.invalid/trovato?rev=4444#trovato-sdk@0.106.0'
QUOTED_JSON="$WORK/dp/we\\\"ird"
{
  printf '{"packages":['
  dp_member a x; printf ','; dp_member b x; printf ','; dp_member c ''; printf ','
  dp_member d x; printf ','; dp_member e x; printf ','
  dp_sdk "$SDK1" "$WORK/dp/one"; printf ','; dp_sdk "$SDK2" "$WORK/dp/two"; printf ','
  dp_sdk "$SDK3" "$WORK/dp/nodocs"; printf ','; dp_sdk "$SDK4" "$QUOTED_JSON"
  printf '],"workspace_members":[],"resolve":{"nodes":['
  dp_node a "\"$SDK1\""; printf ','
  dp_node b "\"registry+https://github.com/rust-lang/crates.io-index#serde@1.0.0\",\"$SDK2\""; printf ','
  dp_node c '"registry+https://github.com/rust-lang/crates.io-index#serde@1.0.0"'; printf ','
  dp_node d "\"$SDK3\""; printf ','
  dp_node e "\"$SDK4\""
  printf ']}}'
} > "$WORK/dp/workspace.json"
docs_path() { # docs_path <member> [metadata file]
  FAKE_DP_PKGID="${1:+path+file:///w/$1#0.1.0}" FAKE_DP_METADATA="${2-$WORK/dp/workspace.json}" \
    CARGO="$WORK/dp/cargo" sh "$DOCS_PATH"
}

expect "docs path: a member gets the docs of the SDK it depends on" 0 docs_path a
has "docs path: the docs two levels above that SDK crate" "$WORK/out" "$WORK/dp/one/docs"
expect "docs path: a member pinning another revision" 0 docs_path b
has "docs path: gets that revision's docs" "$WORK/out" "$WORK/dp/two/docs"
expect "docs path: a member without trovato-sdk fails, in the same workspace" 1 docs_path c
has "docs path: and says why" "$WORK/out" "docs-path: trovato-sdk is not a dependency of path+file:///w/c#0.1.0, so there are no matching docs to find"
expect "docs path: a checkout without docs/ fails" 1 docs_path d
expect "docs path: a checkout path holding a quote" 0 docs_path e
has "docs path: is decoded from the JSON" "$WORK/out" "$QUOTED/docs"
expect "docs path: outside a crate it fails" 1 docs_path ""
expect "docs path: a failing cargo metadata fails" 1 docs_path a ""

# ── import-memory.sh (B451) ────────────────────────────────────────────────
# Stub PostgreSQL tools, cargo, time and trovato, each logging what it was
# given, so the script's database handling is checked with no database.
IM="$WORK/im"
mkdir -p "$IM/bin" "$IM/target/release"
cat > "$IM/bin/createdb" <<'STUB'
#!/usr/bin/env bash
echo "create ${*: -1} pw=${PGPASSWORD-} args=$*" >> "$IM_LOG"
STUB
cat > "$IM/bin/dropdb" <<'STUB'
#!/usr/bin/env bash
echo "drop ${*: -1} pw=${PGPASSWORD-} args=$*" >> "$IM_LOG"
STUB
cat > "$IM/bin/cargo" <<'STUB'
#!/usr/bin/env bash
exit 0
STUB
cat > "$IM/time" <<'STUB'
#!/usr/bin/env bash
shift
"$@"; rc=$?
echo "  1048576  maximum resident set size" >&2
exit $rc
STUB
cat > "$IM/target/release/trovato" <<'STUB'
#!/usr/bin/env bash
echo "import url=$DATABASE_URL" >> "$IM_LOG"
[ -n "${IM_KILL-}" ] && kill -TERM "$PPID" && kill -TERM "$(ps -o ppid= -p "$PPID" | tr -d ' ')"
exit "${IM_EXIT:-0}"
STUB
chmod +x "$IM/bin/"* "$IM/time" "$IM/target/release/trovato"
im() { # im [env...]: one run at 5 records, logging to $IM_LOG
  : > "$WORK/im.log"
  env PATH="$IM/bin:$PATH" CARGO_TARGET_DIR="$IM/target" IMPORT_MEMORY_TIME="$IM/time" \
    IM_LOG="$WORK/im.log" \
    DATABASE_URL="postgres://site:s3cret@db.example:5433/tpl?sslmode=require" \
    "$@" "$ROOT/scripts/import-memory.sh" 5
}
im_dropped_only_created() { # every dropped name was created by the run, earlier
  awk '$1 == "create" { made[$2] = 1 } $1 == "drop" && !made[$2] { bad = 1 } END { exit bad }' "$WORK/im.log"
}

expect "import memory: a run succeeds" 0 im
expect "import memory: drops only what it created" 0 im_dropped_only_created
expect "import memory: drops both copies" 0 test "$(grep -c '^drop ' "$WORK/im.log")" = 2
expect "import memory: no password in the tools' arguments" 1 grep -q 'args=.*s3cret' "$WORK/im.log"
expect "import memory: the password reaches them in PGPASSWORD" 0 grep -q '^create .* pw=s3cret args=' "$WORK/im.log"
expect "import memory: the import keeps host, port and query" 0 \
  grep -qE '^import url=postgres://site:s3cret@db\.example:5433/import_memory_[0-9]+_5_dry_run\?sslmode=require$' "$WORK/im.log"
expect "import memory: a failed import fails the run" 1 im IM_EXIT=1
expect "import memory: and still drops its copy" 0 grep -q '^drop import_memory_[0-9]*_5_dry_run ' "$WORK/im.log"
expect "import memory: an interrupted run fails" 1 im IM_KILL=1
expect "import memory: and an interrupted run drops its copy" 0 grep -q '^drop import_memory_[0-9]*_5_dry_run ' "$WORK/im.log"
expect "import memory: and drops nothing it did not create" 0 im_dropped_only_created
# A name already taken: createdb refuses it, and the run never drops it.
cat > "$IM/bin/createdb" <<'STUB'
#!/usr/bin/env bash
echo "refuse ${*: -1}" >> "$IM_LOG"
exit 1
STUB
expect "import memory: a taken name fails the run" 1 im
expect "import memory: and is never dropped" 1 grep -q '^drop ' "$WORK/im.log"

# ── docs-no-drupal-check.sh (B355d) ──────────────────────────────────────────

NDC="$ROOT/scripts/docs-no-drupal-check.sh"
expect "no drupal: the real tree is clean" 0 "$NDC"
: > "$WORK/nd-empty.txt"
printf 'x | ## About Drupal | reason\n' > "$WORK/nd-allow.txt"
nd_tree() { rm -rf "$WORK/nd"; mkdir -p "$WORK/nd/docs" "$WORK/nd/templates" "$WORK/nd/assets/brand" "$WORK/nd/crates/k/src" "$WORK/nd/plugins/p/migrations"; printf 'Plain text.\n' > "$WORK/nd/docs/a.md"; }
nd_tree
expect "no drupal: a clean fixture tree passes" 0 "$NDC" "$WORK/nd" "$WORK/nd-empty.txt"
printf 'Views came from Drupal.\n' >> "$WORK/nd/docs/a.md"
expect "no drupal: the same tree with one Drupal line fails" 1 "$NDC" "$WORK/nd" "$WORK/nd-empty.txt"
has "no drupal: and names the line" "$WORK/out" "docs/a.md:2:Views came from Drupal."
nd_tree
printf '## About Drupal\n' > "$WORK/nd/docs/a.md"
printf 'docs/a.md | ## About Drupal | an import source\n' > "$WORK/nd-allow.txt"
expect "no drupal: an allowed line passes" 0 "$NDC" "$WORK/nd" "$WORK/nd-allow.txt"
printf '## About Drupal, and how Views came from it\n' > "$WORK/nd/docs/a.md"
expect "no drupal: an allowed line with text appended fails" 1 "$NDC" "$WORK/nd" "$WORK/nd-allow.txt"
has "no drupal: as an unapproved line" "$WORK/out" "docs/a.md:1:## About Drupal, and how Views came from it"
has "no drupal: and as a stale entry" "$WORK/out" "docs-no-drupal: allow list entry matches no line any more: docs/a.md | ## About Drupal"
nd_tree
printf '// Drupal did it this way\nfn f() { let _ = drupal_q_path(); }\n' > "$WORK/nd/crates/k/src/lib.rs"
printf 'Drupal in a migration comment\n' > "$WORK/nd/plugins/p/migrations/001.sql"
printf 'Drupal in a brand sibling\n' > "$WORK/nd/assets/brand/other.md"
expect "no drupal: a Rust comment, an identifier, a migration and a brand sibling pass" 0 "$NDC" "$WORK/nd" "$WORK/nd-empty.txt"
printf 'fn m() -> &'"'"'static str { "Imported from Drupal" }\n' >> "$WORK/nd/crates/k/src/lib.rs"
expect "no drupal: a Rust message naming Drupal fails" 1 "$NDC" "$WORK/nd" "$WORK/nd-empty.txt"
has "no drupal: and names it" "$WORK/out" "crates/k/src/lib.rs:3:fn m() -> &'static str { \"Imported from Drupal\" }"
nd_tree
printf 'Drupal\n' > "$WORK/nd/assets/brand/BRAND.md"
expect "no drupal: assets/brand/BRAND.md is checked" 1 "$NDC" "$WORK/nd" "$WORK/nd-empty.txt"
if [ "$(id -u)" -ne 0 ]; then
  nd_tree
  printf 'Plain.\n' > "$WORK/nd/templates/t.html"; chmod 000 "$WORK/nd/templates/t.html"
  expect "no drupal: an unreadable in scope file fails" 1 "$NDC" "$WORK/nd" "$WORK/nd-empty.txt"
  chmod 644 "$WORK/nd/templates/t.html"
fi
# ── scripts/test-changed.sh selection logic ─────────────────────────────────
#
# A made-up two-package workspace, entirely under $WORK: no real build, no
# real git history. TEST_CHANGED_ROOT_OVERRIDE points the script at it instead
# of this checkout; TEST_CHANGED_OVERRIDE supplies the "changed files" list
# instead of git. The fake cargo answers `metadata` from a canned JSON and
# logs a `test` invocation's arguments instead of building anything.
TC_WS="$WORK/tc-ws"
mkdir -p "$TC_WS/crates/kernel/tests" "$TC_WS/crates/search_index/tests" "$TC_WS/migrations"
echo '// fixture' > "$TC_WS/crates/kernel/tests/redirect_query_test.rs"
echo '// fixture' > "$TC_WS/crates/kernel/tests/front_page_test.rs"
echo 'use services::redirect;' > "$TC_WS/crates/kernel/tests/feed_test.rs"
echo '// fixture' > "$TC_WS/crates/search_index/tests/search_index_test.rs"
echo 'use services::redirect;' > "$TC_WS/crates/search_index/tests/consumer_test.rs"

cat > "$WORK/tc-metadata.json" <<EOF
{"packages": [
  {"name": "trovato-kernel", "manifest_path": "$TC_WS/crates/kernel/Cargo.toml", "targets": [
    {"name": "redirect_query_test", "kind": ["test"], "src_path": "$TC_WS/crates/kernel/tests/redirect_query_test.rs"},
    {"name": "front_page_test", "kind": ["test"], "src_path": "$TC_WS/crates/kernel/tests/front_page_test.rs"},
    {"name": "feed_test", "kind": ["test"], "src_path": "$TC_WS/crates/kernel/tests/feed_test.rs"}
  ]},
  {"name": "trovato-search-index", "manifest_path": "$TC_WS/crates/search_index/Cargo.toml", "targets": [
    {"name": "search_index_test", "kind": ["test"], "src_path": "$TC_WS/crates/search_index/tests/search_index_test.rs"},
    {"name": "consumer_test", "kind": ["test"], "src_path": "$TC_WS/crates/search_index/tests/consumer_test.rs"}
  ]}
]}
EOF

mkdir -p "$WORK/tc-bin"
cat > "$WORK/tc-bin/cargo" <<EOF
#!/bin/sh
if [ "\$1" = metadata ]; then
  cat "$WORK/tc-metadata.json"
elif [ "\$1" = test ]; then
  shift
  echo "cargo test \$*" >> "$WORK/tc-cargo-test.log"
else
  echo "fake cargo: \$*" >&2
  exit 99
fi
EOF
chmod +x "$WORK/tc-bin/cargo"

changed() { # changed <changed-files> <args...>: run the script, capture stdout in $WORK/out
  local files="$1"; shift
  : > "$WORK/tc-cargo-test.log"
  PATH="$WORK/tc-bin:$PATH" TEST_CHANGED_ROOT_OVERRIDE="$TC_WS" TEST_CHANGED_OVERRIDE="$files" \
    "$ROOT/scripts/test-changed.sh" "$@" > "$WORK/out" 2>&1
}

changed "crates/kernel/src/services/redirect.rs"
if grep -q "integration target redirect_query_test" "$WORK/out" \
  && grep -q "integration target feed_test" "$WORK/out" \
  && ! grep -q "integration target search_index_test" "$WORK/out" \
  && grep -q "unit tests (--lib --bins): trovato-kernel" "$WORK/out"; then
  pass "test-changed: a src/ change selects its crate's unit tests and matching targets"
else
  fail "test-changed: a src/ change selects its crate's unit tests and matching targets"; sed 's/^/     /' "$WORK/out"
fi
if grep -q "integration target consumer_test (trovato-search-index)" "$WORK/out"; then
  pass "test-changed: a src/ change selects a matching target of another package"
else
  fail "test-changed: a src/ change selects a matching target of another package"; sed 's/^/     /' "$WORK/out"
fi
if grep -q -e "--test redirect_query_test --test feed_test" "$WORK/tc-cargo-test.log"; then
  pass "test-changed: it runs the selection in one cargo invocation"
else
  fail "test-changed: it runs the selection in one cargo invocation"; sed 's/^/     /' "$WORK/tc-cargo-test.log"
fi

changed "" front_page_test search_index_test
if ! grep -q -e '--lib' "$WORK/tc-cargo-test.log"; then
  pass "test-changed: naming targets alone runs no unit tests"
else
  fail "test-changed: naming targets alone runs no unit tests"; sed 's/^/     /' "$WORK/tc-cargo-test.log"
fi
if grep -q "integration target front_page_test (trovato-kernel): named on the command line" "$WORK/out" \
  && grep -q "integration target search_index_test (trovato-search-index): named on the command line" "$WORK/out"; then
  pass "test-changed: named targets are selected across packages with no change at all"
else
  fail "test-changed: named targets are selected across packages with no change at all"; sed 's/^/     /' "$WORK/out"
fi

changed "crates/kernel/tests/front_page_test.rs"
if grep -q "integration target front_page_test (trovato-kernel): own file" "$WORK/out"; then
  pass "test-changed: a target's own file changing selects it"
else
  fail "test-changed: a target's own file changing selects it"; sed 's/^/     /' "$WORK/out"
fi

changed "crates/kernel/tests/common/mod.rs"
if grep -q "Running everything" "$WORK/out" && grep -q "cargo test --all --no-fail-fast" "$WORK/tc-cargo-test.log"; then
  pass "test-changed: a shared-fixture change runs everything"
else
  fail "test-changed: a shared-fixture change runs everything"; sed 's/^/     /' "$WORK/out"
fi

changed "migrations/20260101000000_x.sql"
if grep -q "Running everything" "$WORK/out" && grep -q "is a migration" "$WORK/out"; then
  pass "test-changed: a migration change runs everything"
else
  fail "test-changed: a migration change runs everything"; sed 's/^/     /' "$WORK/out"
fi

changed "Cargo.lock"
if grep -q "Running everything" "$WORK/out"; then
  pass "test-changed: a Cargo.lock change anywhere runs everything"
else
  fail "test-changed: a Cargo.lock change anywhere runs everything"; sed 's/^/     /' "$WORK/out"
fi

changed ""
if grep -qxF "Nothing in the change set selects a package or a target; nothing to run." "$WORK/out"; then
  pass "test-changed: no changes and no named targets selects nothing"
else
  fail "test-changed: no changes and no named targets selects nothing"; sed 's/^/     /' "$WORK/out"
fi

expect "test-changed: an unknown named target is refused" 1 \
  env PATH="$WORK/tc-bin:$PATH" TEST_CHANGED_ROOT_OVERRIDE="$TC_WS" TEST_CHANGED_OVERRIDE="" \
  "$ROOT/scripts/test-changed.sh" no_such_target_xyz

# ── scripts/test-all.sh reports a failed or missing component ───────────────
#
# A copy of the runner in a made-up checkout, with a fake cargo (a canned
# metadata and build listing, a nextest and doc test whose exit status the case
# chooses), a fake psql, and one fake integration binary.
TA_WS="$WORK/ta ws" # a space in the path is part of the case
mkdir -p "$TA_WS/scripts" "$TA_WS/.config" "$TA_WS/crates/kernel/tests" "$TA_WS/crates/kernel-test-common/src" \
  "$TA_WS/plugins/trovato_blog" "$TA_WS/bin"
cp "$ROOT/scripts/test-all.sh" "$ROOT/scripts/ci-test-shard.sh" "$ROOT/scripts/ci-test-timings.awk" "$TA_WS/scripts/"
cp "$ROOT/.config/ci-test-weights.txt" "$TA_WS/.config/"
cp "$ROOT/crates/kernel-test-common/src/lib.rs" "$TA_WS/crates/kernel-test-common/src/lib.rs"
: > "$TA_WS/plugins/trovato_blog/trovato_blog.wasm"
cat > "$TA_WS/crates/kernel/tests/a_test.rs" <<'EOF'
// fixture
EOF
cat > "$TA_WS/bin/a_test" <<'EOF'
#!/bin/sh
echo "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"
exit "${FAKE_BIN_RC:-0}"
EOF
cat > "$TA_WS/bin/psql" <<'EOF'
#!/bin/sh
case "$*" in *max_connections*) echo 100 ;; esac
exit 0
EOF
cat > "$TA_WS/bin/cargo" <<EOF
#!/bin/sh
case "\$1" in
  metadata) echo '{"packages":[{"name":"trovato-kernel","manifest_path":"$TA_WS/crates/kernel/Cargo.toml","targets":[{"name":"a_test","kind":["test"],"src_path":"$TA_WS/crates/kernel/tests/a_test.rs"}]}]}' ;;
  nextest) exit "\${FAKE_NEXTEST_RC:-0}" ;;
  test)
    case "\$*" in
      *--no-run*) echo '{"reason":"compiler-artifact","profile":{"test":true},"executable":"$TA_WS/bin/a_test","manifest_path":"$TA_WS/crates/kernel/Cargo.toml","target":{"name":"a_test","kind":["test"]}}' ;;
      *--doc*) exit "\${FAKE_DOC_RC:-0}" ;;
    esac ;;
esac
EOF
chmod +x "$TA_WS/bin/"* "$TA_WS/scripts/test-all.sh"
ta() { # ta <expected exit> <label> [VAR=value...]
  local want=$1 label=$2 rc=0; shift 2
  env PATH="$TA_WS/bin:$PATH" DATABASE_URL="postgres://u:p@localhost/db?sslmode=disable" REDIS_URL="redis://localhost" \
    "$@" "$TA_WS/scripts/test-all.sh" --lanes 1 > "$WORK/ta.out" 2>&1 || rc=$?
  if [ "$rc" -eq "$want" ]; then pass "test-all: $label"; else fail "test-all: $label (exit $rc, wanted $want)"; sed 's/^/     /' "$WORK/ta.out"; fi
}
ta 0 "everything passing passes, from a path with a space"
ta 1 "a failing nextest run fails" FAKE_NEXTEST_RC=1
ta 1 "a failing doc test run fails" FAKE_DOC_RC=1
ta 1 "a failing integration binary fails" FAKE_BIN_RC=1
# A lane past 5 would use a Redis database a test keeps and empties.
rc=0
env PATH="$TA_WS/bin:$PATH" DATABASE_URL="postgres://u:p@localhost/db" REDIS_URL="redis://localhost" \
  "$TA_WS/scripts/test-all.sh" --lanes 6 > "$WORK/ta.out" 2>&1 || rc=$?
if [ "$rc" -eq 2 ] && grep -q "at most 5" "$WORK/ta.out"; then
  pass "test-all: more lanes than free Redis databases is refused"
else
  fail "test-all: more lanes than free Redis databases is refused (exit $rc)"; sed 's/^/     /' "$WORK/ta.out"
fi

# ── check-font-licences.sh ───────────────────────────────────────────────────

# font_case <name> <change made to a copy of the good fixture> <the line the
# check must print, or nothing when it must pass>
font_case() {
  rm -rf "$WORK/fonts" && cp -R "$ROOT/scripts/fixtures/fonts/good" "$WORK/fonts"
  (cd "$WORK/fonts" && eval "$2")
  if [ -z "$3" ]; then
    expect "fonts: $1" 0 "$ROOT/scripts/check-font-licences.sh" "$WORK/fonts"
  else
    expect "fonts: $1" 1 "$ROOT/scripts/check-font-licences.sh" "$WORK/fonts"
    has "fonts: $1, said" "$WORK/out" "$3"
  fi
}
font_case "the good fixture passes" ":" ""
font_case "a missing licence fails" "rm demo/OFL.txt" "demo: no licence file (OFL.txt or LICENSE)"
font_case "an edited licence fails" "sed 's/worldwide/nationwide/' demo/OFL.txt > x && mv x demo/OFL.txt" \
  "demo: OFL.txt is not one of the allowed licences (OFL-1.1, Apache-2.0, MIT, CC0-1.0)"
font_case "a condition above the licence terms fails" \
  "{ echo 'Not for commercial use.'; cat demo/OFL.txt; } > x && mv x demo/OFL.txt" \
  "demo: OFL.txt is not one of the allowed licences (OFL-1.1, Apache-2.0, MIT, CC0-1.0)"
font_case "a font missing from its family fails" "rm demo/roman.woff2" "demo: roman.woff2 is in SOURCE.md but missing"
font_case "a missing SOURCE.md fails" "rm demo/SOURCE.md" "demo: no SOURCE.md"
font_case "a family missing from LICENCES.md fails" "grep -v demo LICENCES.md > x && mv x LICENCES.md" \
  "demo: no row in LICENCES.md"
font_case "a file its SOURCE.md checksum does not match fails" "echo changed >> demo/roman.woff2" \
  "demo: roman.woff2 does not match its SHA-256 in SOURCE.md"
font_case "a linked SOURCE.md fails" "mv demo/SOURCE.md ../s.md && ln -s ../../s.md demo/SOURCE.md" "demo: SOURCE.md is a symbolic link"
font_case "a linked family fails" "ln -s demo linked" "linked: is a symbolic link"
font_case "a file that is not a font fails" "touch demo/font.js" "demo: font.js is not a font, a licence or SOURCE.md"
font_case "a hidden file fails" "touch demo/.htaccess" "demo: .htaccess is not a font, a licence or SOURCE.md"
font_case "a file beside the families fails" "touch stray.woff2" "stray.woff2: is not a font family, LICENCES.md or metrics.toml"
font_case "a second licence that is not allowed fails" "echo 'All rights reserved.' > demo/LICENSE" \
  "demo: LICENSE is not one of the allowed licences (OFL-1.1, Apache-2.0, MIT, CC0-1.0)"

# The fixed temp path guard (B575m): a fixed name under temp_dir() fails, a
# Uuid or tempfile passes, an allowed line passes, and a stale entry fails.
temp_case() { # temp_case <name> <want> <rust line> [allow list line]
  local tree="$WORK/temp-$RANDOM"
  mkdir -p "$tree/crates/k/tests"
  printf '%s\n' "fn t() {" "    $3" "}" > "$tree/crates/k/tests/t.rs"
  printf '%s\n' "${4:-# empty}" > "$tree/allow.txt"
  expect "$1" "$2" env TEST_TEMP_PATHS_ALLOWLIST="$tree/allow.txt" "$ROOT/scripts/test-temp-paths-check.sh" "$tree"
}
temp_case "temp guard: a fixed name fails" 1 'let d = std::env::temp_dir().join("fixed");'
has "temp guard: the failure names the line" "$WORK/out" 'crates/k/tests/t.rs:2: fixed temp path: let d = std::env::temp_dir().join("fixed");'
temp_case "temp guard: a fixed /tmp literal fails" 1 'std::fs::write("/tmp/x", "y").unwrap();'
temp_case "temp guard: a name over two lines with a Uuid passes" 0 'let d = std::env::temp_dir().join(format!(
        "x_{}", Uuid::now_v7()));'
temp_case "temp guard: tempfile passes" 0 'let d = tempfile::Builder::new().tempdir_in(std::env::temp_dir());'
temp_case "temp guard: a commented line passes" 0 '// std::env::temp_dir().join("fixed")'
temp_case "temp guard: an allowed line passes" 0 'let d = std::env::temp_dir().join(&name);' 'crates/k/tests/t.rs | join(&name) | name is unique'
temp_case "temp guard: an entry without a reason fails" 1 'let d = std::env::temp_dir().join(&name);' 'crates/k/tests/t.rs | join(&name)'
temp_case "temp guard: a stale entry fails" 1 'let d = 1;' 'crates/k/tests/t.rs | join(&name) | gone'
temp_case "temp guard: TMPDIR read from the environment fails" 1 'let d = PathBuf::from(std::env::var("TMPDIR").unwrap()).join("fixed");'
temp_case "temp guard: temp_dir passed as a function fails" 1 'let d = dir.unwrap_or_else(std::env::temp_dir).join("fixed");'
temp_case "temp guard: a Uuid only in a trailing comment fails" 1 'let d = std::env::temp_dir().join("fixed"); // not a Uuid'
temp_case "temp guard: a tempfile name without random bytes fails" 1 'let d = tempfile::Builder::new().prefix("fixed").rand_bytes(0).tempdir_in(std::env::temp_dir());'
temp_case "temp guard: /var/tmp fails" 1 'std::fs::write("/var/tmp/x", "y").unwrap();'
temp_case "temp guard: a Uuid in the file contents, not the path, fails" 1 'std::fs::write(std::env::temp_dir().join("fixed"), Uuid::now_v7().to_string()).unwrap();'
temp_case "temp guard: the nil Uuid fails" 1 'let d = std::env::temp_dir().join(format!("x_{}", Uuid::nil()));'
temp_case "temp guard: the process id in the path passes" 0 'let d = std::env::temp_dir().join(format!("x_{}", std::process::id()));'
temp_case "temp guard: rand_bytes(0) in the default directory fails" 1 'let d = tempfile::Builder::new().prefix("fixed").rand_bytes(0).tempdir().unwrap();'
temp_case "temp guard: a Uuid in a block comment fails" 1 'let d = std::env::temp_dir().join("fixed"); /* Uuid::now_v7() */'
temp_case "temp guard: a fixed path in a block comment passes" 0 '/* std::env::temp_dir().join("fixed"); */'
temp_case "temp guard: a variable named temp_dir passes" 0 'let p = temp_dir.join("x");'
}

drills_cases() {
# ── rotate-postmark-token.sh and run-drill.sh (BG16e) ────────────────────────
# Against stand-ins that keep the shared mail secret in a file, and give each
# site's Secret the stored token once it was told to sync.

mkdir -p "$WORK/pm/bin" "$WORK/pm/sites"/{trovato-rs,network,third}
cat > "$WORK/pm/bin/aws" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
echo "aws $*" >> "$PM/calls"
case "$1 $2" in
  "secretsmanager describe-secret") echo 1 ;;
  "secretsmanager get-secret-value") cat "$PM/secret" ;;
  "secretsmanager put-secret-value") all="$*"; f="${all##*file://}"; cat "${f%% *}" > "$PM/secret" ;;
  *) echo "unexpected aws $*" >&2; exit 1 ;;
esac
STUB
cat > "$WORK/pm/bin/kubectl" <<'STUB'
#!/usr/bin/env bash
echo "kubectl $*" >> "$PM/calls"
case "$*" in
  *"get deployment trovato -o name") [ "$4" != third ] || { echo "Error from server (NotFound): not found" >&2; exit 1; } ;;
  *"get deployment trovato -o jsonpath"*) printf 'repo/%s@sha256:%064d' "$4" 0 ;;
  *annotate*) echo "log: sync $4" >> "$PM/log" ;;
  *"get secret trovato"*) if [ -e "$PM/stale" ]; then printf old; else jq -j .postmark_server_token "$PM/secret"; fi | openssl base64 -A ;;
  *"apply -f -") cat >> "$PM/applied"; echo "log: mail job" >> "$PM/log" ;;
  *"get job mail-"*) if [ -e "$PM/job-fails" ]; then printf 'Failed '; else printf 'Complete '; fi ;;
  *"get jobs -o json") cat "$PM/jobs" ;;
  *"get pods -l "*) echo pod/drill ;;
  *"get deployment trovato -o json") jq -n --argjson skew "$([ -e "$PM/before-drills" ] && echo 1 || echo 2)" '{spec: {template: {spec: {topologySpreadConstraints: [{maxSkew: $skew, whenUnsatisfiable: "DoNotSchedule"}]}}}}' ;;
  *"get namespace "*) if [ -e "$PM/no-gate" ]; then echo '{"metadata":{"labels":{}}}'; else echo '{"metadata":{"labels":{"eks.amazonaws.com/pod-readiness-gate-inject":"enabled"}}}'; fi ;;
  *"create job"*) echo '{"spec":{"template":{"spec":{"containers":[{"env":[{"name":"FORCE","value":"no"},{"name":"DRILL","value":"all"}]}]}}}}' ;;
  *"get job "*) printf '%s ' "$(cat "$PM/drill-ends")" ;;
esac
STUB
printf '#!/bin/sh\n' > "$WORK/pm/bin/sleep"
# No case builds an image: setup-drills.sh stops here, after its token.
printf '#!/bin/sh\nexit 1\n' > "$WORK/pm/bin/docker"
chmod +x "$WORK/pm/bin"/*
for site in trovato-rs network; do printf 'image: ${IMAGE}\nname: mail-${RUN}\n' > "$WORK/pm/sites/$site/mail-job.yaml.template"; done
cp "$WORK/pm/sites/network/mail-job.yaml.template" "$WORK/pm/sites/third/"
NEW_TOKEN=11111111-2222-3333-4444-555555555555
pm() { # pm <flag file or -> <script> <args>
  local flag="$1" script="$2"; shift 2
  rm -rf "$WORK/pm/state" && mkdir "$WORK/pm/state"
  export PM="$WORK/pm/state"
  echo '{"postmark_server_token":"old","smtp_username":"KEPT"}' > "$PM/secret"
  echo '{"items":[]}' > "$PM/jobs"; echo Complete > "$PM/drill-ends"; : > "$PM/log"; : > "$PM/calls"
  [ "$flag" = - ] || touch "$PM/$flag"
  [ "$flag" != busy ] || echo '{"items":[{"metadata":{"name":"all-1"},"status":{"active":1}}]}' > "$PM/jobs"
  [ "$flag" != fails ] || echo Failed > "$PM/drill-ends"
  PATH="$WORK/pm/bin:$PATH" TMPDIR="$WORK" SITES_DIR="$WORK/pm/sites" \
    INSTALL_JSON="$(jq '.sites.third = .sites["trovato-rs"] | .sites.fourth = .sites["trovato-rs"] | .profiles = {launch: {}}' "$ROOT/deploy/aws/scripts/testdata/install-output.json")" \
    "$ROOT/deploy/aws/scripts/$script" "$@"
}
echo "$NEW_TOKEN" > "$WORK/pm/token"
expect "postmark: a new token goes to every site" 0 pm - rotate-postmark-token.sh --postmark-token-file "$WORK/pm/token"
expect "postmark: it is stored beside the other mail credentials" 0 \
  jq -e --arg t "$NEW_TOKEN" '. == {postmark_server_token: $t, smtp_username: "KEPT"}' "$WORK/pm/state/secret"
expect "postmark: a site takes it before its mail job runs" 0 before "$WORK/pm/state/log" "log: sync network" "log: mail job"
expect "postmark: with the image the site runs" 0 grep -q "image: repo/trovato-rs@sha256:" "$WORK/pm/state/applied"
expect "postmark: a site not added yet is skipped" 1 grep -q "sync third" "$WORK/pm/state/log"
expect "postmark: a site that takes no shared token is skipped" 1 grep -q "sync fourth" "$WORK/pm/state/log"
expect "postmark: the token is on no command line" 1 grep -q "$NEW_TOKEN" "$WORK/pm/state/calls"
expect "postmark: a token given as an argument is refused" 1 pm - rotate-postmark-token.sh "$NEW_TOKEN"
expect "postmark: and nothing is stored" 0 grep -q '"old"' "$WORK/pm/state/secret"
expect "postmark: a site whose secret never takes the token fails" 1 pm stale rotate-postmark-token.sh --postmark-token-file "$WORK/pm/token"
expect "postmark: a failed mail job fails" 1 pm job-fails rotate-postmark-token.sh --postmark-token-file "$WORK/pm/token"

expect "run-drill: one part, now" 0 pm - run-drill.sh cache
expect "run-drill: it is told which, on any day" 0 jq -e '[.spec.template.spec.containers[0].env[].value] == ["yes", "cache"]' "$WORK/pm/state/applied"
expect "run-drill: a drill that failed fails" 1 pm fails run-drill.sh restore
expect "run-drill: never beside another" 1 pm busy run-drill.sh pod
expect "run-drill: and starts nothing" 1 grep -q "create job" "$WORK/pm/state/calls"
expect "run-drill: an unknown part is refused" 1 pm - run-drill.sh everything

# setup-drills.sh, up to the token it stores first: a site whose zones would
# fail their drills is refused before that.
echo "load_token_0123456789" > "$WORK/pm/load-token"
printf 'metadata:\n  name: trovato\n  namespace: network\n' > "$WORK/pm/sites/network/30-config.yaml"
stores() { pm "$1" setup-drills.sh network --load-token-file "$WORK/pm/load-token" >"$WORK/pm/out" 2>&1; grep -q load_token_0123456789 "$WORK/pm/state/secret"; }
expect "setup-drills: a site rendered for the drills gets on" 0 stores -
expect "setup-drills: one that keeps a lost zone's servers waiting is refused" 1 stores before-drills
expect "setup-drills: and told what to do" 0 grep -q "render and apply it first" "$WORK/pm/out"
expect "setup-drills: one without the load balancer's readiness gate too" 1 stores no-gate
expect "setup-drills: the token is on no command line" 1 grep -q load_token_0123456789 "$WORK/pm/state/calls"

# ── deploy/aws/scripts/replay-erasures.sh, and the runbook that calls it ────
# The Job it makes, from a Deployment with no servers.

mkdir -p "$WORK/replay/bin"
cat > "$WORK/replay/bin/kubectl" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  *"get deployment"*) jq -n --argjson n "$(cat "$REPLAY/replicas")" '{metadata: {name: "trovato", namespace: "site"}, spec: {replicas: $n, template: {metadata: {labels: {"app.kubernetes.io/component": "server"}}, spec: {serviceAccountName: "trovato", topologySpreadConstraints: [{maxSkew: 1}], containers: [{name: "trovato", image: "repo@sha256:1", envFrom: [{secretRef: {name: "trovato"}}], readinessProbe: {periodSeconds: 5}, lifecycle: {}, ports: []}]}}}}' ;;
  *"apply -f -"*) cat > "$REPLAY/job" ;;
  *"get job"*) printf '%s ' "$(cat "$REPLAY/ends")" ;;
  *logs*) echo "replayed 1" ;;
esac
STUB
chmod +x "$WORK/replay/bin/kubectl"
replay() { # replay <servers> <how the job ends>
  rm -f "$WORK/replay/job"; echo "$1" > "$WORK/replay/replicas"; echo "$2" > "$WORK/replay/ends"
  PATH="$WORK/replay/bin:$PATH" REPLAY="$WORK/replay" TMPDIR="$WORK" "$ROOT/deploy/aws/scripts/replay-erasures.sh" site
}
expect "replay: a site with servers is refused" 1 replay 2 Complete
expect "replay: and no job is made" 1 test -e "$WORK/replay/job"
expect "replay: a site with none" 0 replay 0 Complete
expect "replay: erasures first, then the caches, and either failing fails" 0 \
  jq -e '.spec.template.spec.containers[0].command == ["sh", "-ec", "./trovato user replay-erasures; ./trovato cache clear"] and .spec.backoffLimit == 0' "$WORK/replay/job"
expect "replay: with the servers' image and settings, and no request sent to it" 0 \
  jq -e '.spec.template | .metadata.labels["app.kubernetes.io/component"] == "replay" and (.spec | .restartPolicy == "Never" and .serviceAccountName == "trovato" and (.containers[0] | .image == "repo@sha256:1" and .envFrom[0].secretRef.name == "trovato" and (has("readinessProbe") | not)))' "$WORK/replay/job"
expect "replay: a job that fails fails, so the site stays closed" 1 replay 0 Failed

# The runbook's commands in the order they must run: the data is replaced
# before its files are named, and nothing serves before the erasures are done.
runbook() { # runbook <heading>: the commands of that section
  awk -v h="## $1" '/^## / { on = ($0 == h) } on && /^```/ { code = !code; next } on && code' "$ROOT/docs/deployment/restore-runbook.md"
}
runbook "One site, back to a moment" > "$WORK/replay/commands"
awk '{ for (i = 1; i <= n; i++) if (index($0, want[i]) && !at[i]) at[i] = NR }
  BEGIN { n = split("--replicas=0|create job hands|hands dump|hands replace then|hands names|--in-place --at \"$AT\" --names names.txt --dry-run|scripts/deploy.sh|scripts/replay-erasures.sh|--replicas=\"$(out .web_replicas.min)\"", want, "|") }
  END { for (i = 1; i <= n; i++) { if (!at[i]) print "missing: " want[i]; else if (at[i] <= last) print "too early: " want[i]; last = at[i] } }' "$WORK/replay/commands" > "$WORK/replay/order"
expect "runbook: a site is restored, cleaned, and only then opened" 0 test ! -s "$WORK/replay/order"
grep -oE '^\*\*[0-9]+\.' "$ROOT/docs/deployment/restore-runbook.md" | head -n 8 | tr -dc '0-9' > "$WORK/replay/steps"
expect "runbook: no step of it is missing" 0 test "$(cat "$WORK/replay/steps")" = 12345678
}

ci_tools_cases() {
# The database of a CI job: only a job that asks has its server tuned.
DBR="$WORK/dbr"; mkdir -p "$DBR/bin"
cat > "$DBR/bin/psql" <<'EOF'
#!/usr/bin/env bash
echo "$*" >> "$DBR_LOG"
case "$*" in
  *temp_file_limit*) echo 5GB ;;
  *) echo f ;;
esac
EOF
chmod +x "$DBR/bin/psql"
dbr() {
  : > "$DBR/log"
  env PATH="$DBR/bin:$PATH" DBR_LOG="$DBR/log" DATABASE_URL=postgres://app:x@localhost/t \
    SUPERUSER_DATABASE_URL=postgres://root:x@localhost/t "$@" "$ROOT/scripts/ci-database-role.sh"
}
dbr_tuned() { grep -c "ALTER SYSTEM SET" "$DBR/log"; }
expect "database role: a job that asks for nothing" 0 dbr
if [ "$(dbr_tuned)" = 0 ]; then pass "database role: keeps its server's settings"; else fail "database role: keeps its server's settings"; fi
expect "database role: a job that asks for the tuning" 0 dbr CI_DATABASE_TUNING=1
if [ "$(dbr_tuned)" = 4 ]; then pass "database role: has its server tuned"; else fail "database role: has its server tuned"; fi

# ── ci-check-image-registries (B575g, in Rust since B575u) ──────────────────
# The cases are also the crate's unit tests (crates/ci-tools); here they run
# through the binary, end to end. Built once, here, through
# scripts/ci-tools-bin.sh, so every case runs what this tree builds wherever
# Cargo is configured to put it, and none pays for `cargo run` (B575ad).

# shellcheck source=scripts/ci-tools-bin.sh
. "$ROOT/scripts/ci-tools-bin.sh"
ci_tools_build
reg_bin() { "$CI_CHECK_IMAGE_REGISTRIES" "$@"; }
reg() { printf '%s\n' "$1" > "$WORK/reg.yml"; reg_bin "$WORK/reg.yml"; }
expect "registries: the repository passes" 0 reg_bin
expect "registries: a missing file fails" 1 reg_bin "$WORK/no-such-file.yml"
expect "registries: a bare official image fails" 1 reg '        image: postgres:16'
expect "registries: a quoted one fails" 1 reg '        image: "redis:7"'
expect "registries: a tagless one fails" 1 reg '        image: redis'
expect "registries: library/ fails" 1 reg '        image: library/postgres:16'
expect "registries: docker.io/ fails" 1 reg '        image: docker.io/library/postgres:16'
expect "registries: index.docker.io fails" 1 reg '        image: index.docker.io/library/redis:7'
expect "registries: a Docker Hub user image fails" 1 reg '        image: aquasec/trivy:0.76.2'
expect "registries: a matrix entry fails" 1 reg '          - image: postgres:16'
expect "registries: a job container fails" 1 reg '    container: node:20'
expect "registries: a docker:// action fails" 1 reg '      - uses: docker://alpine:3.20'
expect "registries: docker run fails" 1 reg '        run: docker run --rm -e A=b -v "$X":/x -p 1:2 postgres:16 psql'
expect "registries: a continued docker run fails" 1 reg 'docker run --rm \
  --name x \
  redis:7 redis-server'
expect "registries: docker pull fails" 1 reg 'if docker pull --quiet redis:7; then :; fi'
expect "registries: docker container run fails" 1 reg 'docker container run -d redis:7'
expect "registries: an IMAGE assignment fails" 1 reg 'TRIVY_IMAGE="aquasec/trivy:0.76.2@sha256:8f6bb947dbc528902e11f2f5be52f7b519f6a39d5d148f41166f2040499768fb"'
expect "registries: docker.io text anywhere fails" 1 reg '        run: echo pulling docker.io/library/postgres:16'
expect "registries: a build without BASE_REGISTRY fails" 1 reg '      - uses: docker/build-push-action@v6
        with:
          context: .'
expect "registries: a build from Docker Hub fails" 1 reg '      - uses: docker/build-push-action@v6
        with:
          build-args: BASE_REGISTRY=docker.io/library'
expect "registries: a build from the mirror passes" 0 reg '      - uses: docker/build-push-action@v6
        with:
          build-args: BASE_REGISTRY=public.ecr.aws/docker/library
      - run: true'
expect "registries: a flow style image fails" 1 reg 'services: { redis: { image: redis:7 } }'
expect "registries: a quoted key fails" 1 reg '  "image": "postgres:16"'
expect "registries: a lower case *_image key fails" 1 reg '        pg_image: [postgres:16]'
expect "registries: registry.hub.docker.com fails" 1 reg 'y: registry.hub.docker.com/library/redis:7'
expect "registries: docker run after an assignment fails" 1 reg 'X=1 docker run redis:7'
expect "registries: docker run under timeout fails" 1 reg 'timeout 60 docker run --rm redis:7'
expect "registries: docker pull under nohup fails" 1 reg 'nohup docker pull redis:7'
expect "registries: setup-buildx without a builder image fails" 1 reg '      - uses: docker/setup-buildx-action@v3
      - run: true'
expect "registries: a Docker Hub builder image fails" 1 reg '      - uses: docker/setup-buildx-action@v3
        with:
          driver-opts: image=moby/buildkit:latest'
expect "registries: a Docker Hub builder image outside the mirror fails" 1 reg '      - uses: docker/setup-buildx-action@v3
        with:
          driver-opts: image=moby/buildkit:buildx-stable-1'
expect "registries: the docker driver passes" 0 reg '      - uses: docker/setup-buildx-action@v3
        with:
          driver: docker'
expect "registries: a value flag is not the image" 0 reg 'docker run --pids-limit 100 --rm public.ecr.aws/docker/library/redis:7'
expect "registries: a Docker action Dockerfile passes" 0 reg '  image: Dockerfile'
expect "registries: a second docker command on a line fails" 1 reg 'run: docker pull ghcr.io/example/app:1 && docker pull postgres:16'
expect "registries: a block scalar image fails" 1 reg '    image: >-
      postgres:16'
expect "registries: a builder image in a driver-opts block fails" 1 reg '      - uses: docker/setup-buildx-action@v3
        with:
          driver-opts: |
            image=moby/buildkit:latest'
expect "registries: an image named http... fails" 1 reg 'IMAGE=httpd:2.4'
expect "registries: a URL assigned to an IMAGE name passes" 0 reg 'IMAGE_URL=https://example.com/a/b'
expect "registries: the ECR Public mirror passes" 0 reg '        image: public.ecr.aws/docker/library/postgres:16'
expect "registries: GHCR passes" 0 reg '        image: ghcr.io/aquasecurity/trivy:0.76.2'
expect "registries: a local registry passes" 0 reg '        image: localhost:5000/postgres:16'
expect "registries: an allowlisted image passes" 0 reg '        image: pgvector/pgvector:pg17'
expect "registries: a variable passes" 0 reg '        image: ${{ matrix.image }}'
expect "registries: a comment passes" 0 reg '        # image: postgres:16 was here'
expect "registries: docker in a message passes" 0 reg 'echo "docker pull of the image failed" >&2'
expect "registries: docker run of a variable passes" 0 reg 'docker run -d --name "$NAME" "$IMAGE" server /data'

# ── flake-gate --manifest-from with no git repository (B575by) ───────────────
# As in the self hosted Build tests job, whose tree is a copy without .git.
echo '{"reason":"compiler-artifact","manifest_path":"'"$ROOT"'/crates/kernel/Cargo.toml","package_id":"path+file://'"$ROOT"'/crates/kernel#trovato-kernel@0.1.0","target":{"kind":["test"],"name":"cluster_test"},"profile":{"test":true},"executable":"/t/cluster_test-1"}' > "$WORK/cargo.json"
no_git_manifest() { (cd "${1:-$ROOT}" && GIT_DIR="$WORK/no-such-repository" "$FLAKE_GATE" --manifest-from "$WORK/cargo.json"); }
expect "manifest: written from the checkout's root with no git repository" 0 no_git_manifest
has "manifest: and names the test and its package's directory" "$WORK/out" "test trovato-kernel cluster_test /t/cluster_test-1 $ROOT/crates/kernel"
expect "manifest: from a directory that is no checkout it fails" 1 no_git_manifest "$WORK"

# ── ci-check-cache-env (B575an, B575az) ─────────────────────────────────────
# The Flake gate's rust-cache step sees the CARGO and RUST
# variables Build tests' does, or its key is one nothing saves. Each case
# edits a copy of the real workflows with sed; one that changed nothing fails,
# and so does one that fails for any reason but the finding it is for.

# cache_env <name> <file> <sed expression> <finding>
cache_env() {
  local got=0
  rm -rf "$WORK/cache-env"
  mkdir -p "$WORK/cache-env/.github"
  cp -R "$ROOT/.github/workflows" "$WORK/cache-env/.github/workflows"
  cp "$ROOT/rust-toolchain.toml" "$WORK/cache-env/"
  sed "$3" "$ROOT/$2" > "$WORK/cache-env/$2"
  if cmp -s "$ROOT/$2" "$WORK/cache-env/$2"; then fail "cache env: $1: the edit changed nothing"; return; fi
  "$CI_CHECK_CACHE_ENV" "$WORK/cache-env" > "$WORK/out" 2>&1 || got=$?
  if [ "$got" = 1 ] && grep -qF -- "$4" "$WORK/out"; then
    pass "cache env: $1"
  else
    fail "cache env: $1 (exit $got, wanted 1 and: $4)"; sed 's/^/     /' "$WORK/out"
  fi
}
gate_yml=.github/workflows/flake-gate.yml
expect "cache env: the repository passes" 0 "$CI_CHECK_CACHE_ENV"
cache_env "the gate without RUST_TOOLCHAIN fails" "$gate_yml" '/^  RUST_TOOLCHAIN:/d' \
  "variable RUST_TOOLCHAIN is not set for job flake-gate"
cache_env "the gate with another toolchain fails" "$gate_yml" 's/^  RUST_TOOLCHAIN:.*/  RUST_TOOLCHAIN: "1.0.0"/' \
  "variable RUST_TOOLCHAIN is \`1.0.0\` for job flake-gate"
cache_env "the gate installing another toolchain fails" "$gate_yml" 's/^\( *toolchain:\) .*/\1 1.0.0/' \
  "job flake-gate installs the toolchain \`1.0.0\`"
cache_env "a variable only Build tests' workflow has fails" .github/workflows/ci.yml 's/^  CARGO_INCREMENTAL: 0/&\
  CARGO_NET_RETRY: 5/' "variable CARGO_NET_RETRY is not set for job flake-gate"
cache_env "a channel the workflows do not repeat fails" rust-toolchain.toml 's/^channel = .*/channel = "1.0.0"/' \
  "rust-toolchain.toml's channel is \`1.0.0\`"
expect "cache env: a missing repository fails" 1 "$CI_CHECK_CACHE_ENV" "$WORK/no-such-directory"

# ── ci-check-site-manifests ──────────────────────────────────────────────────
# ci.yml skips deploy/aws/sites/ and nothing else but Markdown, and
# site-manifests.yml covers it, so no change falls between the two. The cases
# edit copies of the committed workflows; the crate's unit tests have more.

WF="$ROOT/.github/workflows"
site_wf() { "$CI_CHECK_SITE_MANIFESTS" "$WORK/site-ci.yml" "$WORK/site-new.yml"; }
# site_edit <ci|new> <nth> <pattern> <replacement>: fresh copies, with the nth
# line that is exactly <pattern> replaced (by nothing when empty).
site_edit() {
  cp "$WF/ci.yml" "$WORK/site-ci.yml"
  cp "$WF/site-manifests.yml" "$WORK/site-new.yml"
  awk -v nth="$2" -v from="$3" -v to="$4" '
    $0 == from && ++n == nth { hit = 1; if (to != "") print to; next } { print }
    END { exit !hit }' "$WORK/site-$1.yml" > "$WORK/site-edited.yml" || { fail "site manifests: no line $2 of '$3' to edit"; return; }
  mv "$WORK/site-edited.yml" "$WORK/site-$1.yml"
}
expect "site manifests: the workflows as committed pass" 0 "$CI_CHECK_SITE_MANIFESTS"
nth=0
for on in push pull_request; do
  nth=$((nth + 1))
  site_edit ci "$nth" "      - '!deploy/aws/sites/**'" ""
  expect "site manifests: ci.yml's $on filter without the exclusion fails" 1 site_wf
  has "site manifests: and says which filter lost it" "$WORK/out" "::error::ci.yml, $on: the filter lost '!deploy/aws/sites/**'"
  site_edit ci "$nth" "      - '!deploy/aws/sites/**'" "      - '!deploy/aws/**'"
  expect "site manifests: a wider exclusion in ci.yml's $on filter fails" 1 site_wf
  site_edit ci "$nth" "      - '!**/*.md'" "      - '!**/*.md'\\n      - '!deploy/hosted/**'"
  expect "site manifests: another exclusion in ci.yml's $on filter fails" 1 site_wf
  site_edit new "$nth" "      - 'deploy/aws/sites/**'" "      - 'deploy/aws/sites/network/**'"
  expect "site manifests: a narrower $on filter in site-manifests.yml fails" 1 site_wf
  site_edit new 1 "  $on:" "  merge_group:"
  expect "site manifests: site-manifests.yml without $on fails" 1 site_wf
done
site_edit new 1 "    uses: ./.github/workflows/infrastructure.yml" "    uses: ./.github/workflows/lean.yml"
expect "site manifests: site-manifests.yml without the infrastructure checks fails" 1 site_wf

# ── ci-check-self-hosted-actor (S25j) ───────────────────────────────────────
# The runner's job started hook refuses any actor but jeremyandrews, so every
# runs-on route to ks-amd64 must require that actor: Build tests' push clause
# did not, and the pin bump bot's merges to main went there and failed. The
# cases run on ci.yml as committed and on Build tests' expression as it stood
# before the fix; the crate's unit tests have the expression's other shapes.

sha_bin() { "$CI_CHECK_SELF_HOSTED_ACTOR" "$@"; }
sha() { # sha <workflow text> [file name]: the check run on a directory holding it
  rm -rf "$WORK/sha" && mkdir "$WORK/sha" && printf '%s\n' "$1" > "$WORK/sha/${2:-w.yml}"
  sha_bin "$WORK/sha"
}
expect "self hosted actor: the repository's workflows pass" 0 sha_bin
# Build tests' runs-on as it stood before S25j: its push clause lacked the actor.
expect "self hosted actor: Build tests' unfixed push clause fails" 1 sha "jobs:
  build-tests:
    runs-on: >-
      \${{ (github.repository == 'jeremyandrews/trovato'
           && (   (vars.TROVATO_SELF_HOSTED == 'on'
                   && (   (github.event_name == 'push' && github.ref == 'refs/heads/main')
                       || (github.event_name == 'workflow_dispatch' && github.actor == 'jeremyandrews')
                       || (github.event_name == 'pull_request'
                           && github.event.pull_request.head.repo.full_name == github.repository
                           && github.actor == 'jeremyandrews')))
               || (github.event_name == 'workflow_dispatch'
                   && github.actor == 'jeremyandrews'
                   && inputs.build_tests_runner == 'ks-amd64')))
          && 'ks-amd64' || 'ubuntu-latest' }}"
cp "$WORK/out" "$WORK/sha.out"
expect "self hosted actor: and the failure names the push clause" 0 grep -qF "w.yml:3: runs-on routes to ks-amd64 when github.repository == 'jeremyandrews/trovato' && vars.TROVATO_SELF_HOSTED == 'on' && github.event_name == 'push' && github.ref == 'refs/heads/main' without requiring github.actor == 'jeremyandrews'" "$WORK/sha.out"
expect "self hosted actor: ci.yml as committed passes" 0 sha_bin "$ROOT/.github/workflows/ci.yml"
expect "self hosted actor: a plain runs-on ks-amd64 fails" 1 sha 'on: push
jobs:
  b:
    runs-on: ks-amd64'
expect "self hosted actor: a label list fails" 1 sha 'jobs: {b: {runs-on: [self-hosted, ks-amd64]}}'
expect "self hosted actor: a route without the actor fails" 1 sha "jobs:
  b:
    runs-on: \${{ github.event_name == 'push' && 'ks-amd64' || 'ubuntu-latest' }}"
expect "self hosted actor: the actor on one clause of two fails" 1 sha "jobs:
  b:
    runs-on: >-
      \${{ ((github.event_name == 'push' && github.actor == 'jeremyandrews')
            || github.event_name == 'schedule')
           && 'ks-amd64' || 'ubuntu-latest' }}"
expect "self hosted actor: a negated actor test fails" 1 sha "jobs:
  b:
    runs-on: \${{ github.actor != 'jeremyandrews' && 'ks-amd64' || 'ubuntu-latest' }}"
expect "self hosted actor: an unreadable expression fails" 1 sha "jobs:
  b:
    runs-on: \${{ (github.actor == 'jeremyandrews' && 'ks-amd64' || 'ubuntu-latest' }}"
expect "self hosted actor: a .yaml file is checked too" 1 sha 'jobs: {b: {runs-on: ks-amd64}}' w.yaml
expect "self hosted actor: a route requiring the actor passes" 0 sha "jobs:
  b:
    runs-on: >-
      \${{ (github.event_name == 'push' || github.event_name == 'pull_request')
           && github.actor == 'jeremyandrews'
           && 'ks-amd64' || 'ubuntu-latest' }}"
expect "self hosted actor: ks-amd64 in a comment or an input passes" 0 sha 'on:
  workflow_dispatch:
    inputs:
      r: {type: choice, options: [hosted, ks-amd64]}
jobs:
  b:
    # never ks-amd64
    runs-on: ubuntu-latest  # nor ks-amd64'
expect "self hosted actor: a missing directory fails" 1 sha_bin "$WORK/no-such-directory"
rm -rf "$WORK/sha-empty" && mkdir "$WORK/sha-empty"
expect "self hosted actor: a directory with no workflow fails" 1 sha_bin "$WORK/sha-empty"

# ── ci-tools-bin.sh (B575ad) ────────────────────────────────────────────────
# A failed build, or one that names no binary, leaves no CI_CHECK_ path
# behind, even one the caller inherited from another build or checkout, so a
# guard can never pass by running a stale binary. A fake cargo on PATH.

mkdir -p "$WORK/fakecargo-fail" "$WORK/fakecargo-nobin"
printf '#!/bin/sh\necho "error: could not compile" >&2\nexit 101\n' > "$WORK/fakecargo-fail/cargo"
printf '#!/bin/sh\necho %s\n' "'{\"reason\":\"build-finished\",\"success\":true}'" > "$WORK/fakecargo-nobin/cargo"
chmod +x "$WORK/fakecargo-fail/cargo" "$WORK/fakecargo-nobin/cargo"
# helper_left_nothing <fake cargo dir>: with every path inherited, the build
# must fail and leave none set.
helper_left_nothing() {
  CI_CHECK_IMAGE_REGISTRIES=/usr/bin/true CI_CHECK_NO_NEW_PYTHON=/usr/bin/true FLAKE_GATE=/usr/bin/true FLAKE_GATE_ISSUES=/usr/bin/true FLAKE_LINT=/usr/bin/true CI_CHECK_PENDING_LIST=/usr/bin/true CI_CHECK_SITE_MANIFESTS=/usr/bin/true CI_CHECK_CACHE_ENV=/usr/bin/true CI_CHECK_SHARED_FILES=/usr/bin/true PATH="$1:$PATH" \
    bash -c '. "$0/scripts/ci-tools-bin.sh"; if ci_tools_build; then exit 1; fi
      [ -z "${CI_CHECK_IMAGE_REGISTRIES:-}${CI_CHECK_NO_NEW_PYTHON:-}${FLAKE_GATE:-}${FLAKE_GATE_ISSUES:-}${FLAKE_LINT:-}${CI_CHECK_PENDING_LIST:-}${CI_CHECK_SITE_MANIFESTS:-}${CI_CHECK_CACHE_ENV:-}${CI_CHECK_SHARED_FILES:-}" ]' "$ROOT"
}
expect "ci-tools-bin: a failed build unsets inherited paths" 0 helper_left_nothing "$WORK/fakecargo-fail"
expect "ci-tools-bin: a build naming no binary unsets inherited paths" 0 helper_left_nothing "$WORK/fakecargo-nobin"
# The real binary, asked as a Test shard asks: that answer and no other.
expect "changed jobs: the second pass alone" 0 "$CI_CHANGED_JOBS" pull_request 7 second_pass
if [ "$(grep -c "=" "$WORK/out")" = 1 ] && grep -q "^second_pass=" "$WORK/out"; then pass "changed jobs: and nothing else"; else fail "changed jobs: and nothing else"; fi
expect "changed jobs: no other answer alone" 1 "$CI_CHANGED_JOBS" pull_request 7 harness
expect "ci-tools-bin: the real build sets each path" 0 test -x "$CI_CHECK_IMAGE_REGISTRIES" -a -x "$CI_CHECK_NO_NEW_PYTHON" -a -x "$FLAKE_GATE" -a -x "$FLAKE_GATE_ISSUES" -a -x "$FLAKE_LINT" -a -x "$CI_CHECK_PENDING_LIST" -a -x "$CI_CHECK_SITE_MANIFESTS" -a -x "$CI_CHECK_CACHE_ENV" -a -x "$CI_CHECK_SELF_HOSTED_ACTOR" -a -x "$CI_CHECK_SHARED_FILES"

# ── ci-check-shared-files (B625), through scripts/changelog-check.sh ────────
# The check warns and never fails: a hand edit of the bot owned weights file
# prints a warning, the refresh workflow's own commit prints none, and the
# script exits 0 either way. The fixture holds a copy of changelog-check.sh
# and runs the binary built above (CI_CHECK_SHARED_FILES).

SF="$WORK/shared-files"
SF_BOT_NAME='github-actions[bot]'
SF_BOT_EMAIL='41898282+github-actions[bot]@users.noreply.github.com'
sf_git() {
  git -C "$SF" -c user.name="${SF_NAME:-Someone}" -c user.email="${SF_EMAIL:-someone@example.com}" \
    -c commit.gpgsign=false "$@"
}
# sf_commit <file> <text>: write the file and commit it.
sf_commit() {
  mkdir -p "$SF/$(dirname "$1")"
  printf '%s\n' "$2" > "$SF/$1"
  sf_git add -A
  sf_git commit -q -m "$1"
}
# sf_run <head branch> [binary]: the changelog check against main, its output in sf.out.
sf_run() {
  (cd "$SF" && SHARED_FILES_BRANCH="$1" CI_CHECK_SHARED_FILES="${2:-$CI_CHECK_SHARED_FILES}" \
    ./scripts/changelog-check.sh main) > "$WORK/sf.out" 2>&1
}
sf_warned() { grep -q '^::warning::\.config/ci-test-weights\.txt is owned by \.github/workflows/refresh-weights\.yml' "$WORK/sf.out"; }
sf_silent() { ! grep -q '::warning::' "$WORK/sf.out"; }
mkdir -p "$SF/scripts"
sf_git init -q -b main
cp "$ROOT/scripts/changelog-check.sh" "$SF/scripts/"
sf_commit .config/ci-test-weights.txt "a_test 10"
sf_git switch -q -c feature
sf_commit .config/ci-test-weights.txt "a_test 12"
expect "shared files: a hand edited weights file exits 0" 0 sf_run feature
expect "shared files: a hand edited weights file warns" 0 sf_warned
expect "shared files: the warning says to take main's version" 0 grep -qF 'git checkout origin/main -- .config/ci-test-weights.txt' "$WORK/sf.out"
sf_git switch -q -c ci/refresh-weights main
SF_NAME=$SF_BOT_NAME SF_EMAIL=$SF_BOT_EMAIL sf_commit .config/ci-test-weights.txt "a_test 11"
expect "shared files: the bot's refresh exits 0" 0 sf_run ci/refresh-weights
expect "shared files: the bot's refresh does not warn" 0 sf_silent
sf_git switch -q -c renamed
expect "shared files: the bot's commits on another branch exit 0" 0 sf_run renamed
expect "shared files: the bot's commits on another branch do not warn" 0 sf_silent
sf_git switch -q feature
expect "shared files: no binary, the check is skipped and the script exits 0" 0 sf_run feature /no/such/ci-check-shared-files
expect "shared files: no binary says it skipped" 0 grep -q 'shared files check .* skipped' "$WORK/sf.out"
# The toolchain the Changelog Fragment job installs only for this check: a
# failed install must not fail the job.
sf_toolchain_optional() {
  awk '/^  changelog:/ { job = 1; next } job && /^  [a-z]/ { job = 0 }
       job && /uses: dtolnay\/rust-toolchain/ { getline; print; exit }' "$ROOT/.github/workflows/ci.yml" |
    grep -qx '        continue-on-error: true'
}
expect "shared files: the Changelog job's toolchain step cannot fail the job" 0 sf_toolchain_optional
sf_git switch -q -c ci/refresh-weights-fix feature
expect "shared files: a hand edit on a branch named like the bot's exits 0" 0 sf_run ci/refresh-weights-fix
expect "shared files: a hand edit on a branch named like the bot's warns" 0 sf_warned
# A pull request that changes no shared file never builds the check: the
# binary named here does not exist, and the script does not reach for it.
sf_git switch -q -c docs-only main
sf_commit docs/note.md "a note"
expect "shared files: no shared file changed exits 0" 0 sf_run docs-only /no/such/ci-check-shared-files
expect "shared files: no shared file changed, nothing built or run" 0 grep -q 'no shared file changed' "$WORK/sf.out"
expect "shared files: no shared file changed, no skip line" 1 grep -q 'shared files check .* skipped' "$WORK/sf.out"
}

# The hanging group of the small runner below leaves a process outside its tree.
last_stopped() {
  local p
  for p in $(cat "$1"/groups/state/*.pid 2> /dev/null); do
    case "$(ps -o args= -p "$p" 2> /dev/null)" in ("sleep 62"*) kill -KILL "$p" 2> /dev/null || true ;; esac
  done
}

last_cases() {
# ── case-groups.sh (B575bc) ─────────────────────────────────────────────────
# The runner of this script's own groups, driven by a small one: a failed case
# and a group cut short fail the run, a group that hangs holds back no other's
# output, and a run that is stopped leaves no process and no directory.

mkdir -p "$WORK/groups"
cat > "$WORK/groups/run" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
. "$ROOT/scripts/case-groups.sh"
WORK="$G/work" FAILS=0 TIMES="$G/times"
mkdir "$WORK"
trap finish EXIT
trap 'exit 143' TERM
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }
good_cases() { echo "ok   good: a case"; }
bad_cases() { fail "bad: one"; echo "     its own output"; fail "bad: two"; }
short_cases() { echo "ok   short: its first case"; false; echo "ok   short: never"; }
# A child in the group's tree, one in a process group of its own, both deaf to
# TERM, and one whose parent has ended.
hang_cases() {
  (trap '' TERM; exec sleep 621) & echo $! > "$G/child.pid"
  set -m; (trap '' TERM; exec sleep 622) & echo $! > "$G/own.pid"; set +m
  bash -c 'sleep 623 > /dev/null 2>&1 & echo $! > "$0/left.pid"' "$G"
  echo "ok   hang: its first case"
  sleep 624 & echo $! > "$G/shell.pid"
  : > "$G/hangs"
  wait
}
hang_stopped() { kill -KILL "$(cat "$G/left.pid")"; }
# Alike but for the order they end in, which the files they wait for settle.
first_cases() { while [ ! -e "$G/go" ]; do command sleep 0.1; done; echo "ok   first: a case"; }
second_cases() { : > "$G/second"; echo "ok   second: a case"; }
# What room does while it waits: each time, the groups it waits for.
if [ -n "${ROOM:-}" ]; then
  sleep() { printf '%s\n' "$BACKGROUND" | sed 's/:[0-9]*//g' >> "$G/waits"; command sleep "$@"; }
fi
for group in $1; do
  [ -z "${ROOM:-}" ] || room "$ROOM"
  in_background "$group"
done
if [ -n "${REST_FAILS:-}" ]; then while [ ! -e "$G/hangs" ]; do sleep 1; done; false; fi
collect
echo "$FAILS failed"
[ "$FAILS" = 0 ]
STUB
chmod +x "$WORK/groups/run"
groups_run() { # groups_run <groups>: its output in groups/log, its status
  rm -rf "$WORK/groups/state" && mkdir "$WORK/groups/state"
  G="$WORK/groups/state" ROOT="$ROOT" "$WORK/groups/run" "$1" > "$WORK/groups/log" 2>&1
}
# groups_wait <what to run until it passes>: at most 20 s, far above its need.
groups_wait() {
  local n=0
  while ! "$@"; do n=$((n + 1)); [ "$n" -lt 20 ] || return 1; sleep 1; done
}
groups_ended() { # no process the hanging group started still runs
  local p
  for p in child own left shell; do
    [ -s "$WORK/groups/state/$p.pid" ] || return 1
    if kill -0 "$(cat "$WORK/groups/state/$p.pid")" 2> /dev/null; then return 1; fi
  done
}
# groups_clean: ends what a failed check above found still running.
groups_clean() {
  local p
  for p in "$WORK/groups/state"/*.pid; do kill -KILL "$(cat "$p")" 2> /dev/null || true; done
}
expect "groups: every group passing passes" 0 groups_run "good"
has "groups: its cases are printed" "$WORK/groups/log" "ok   good: a case"
expect "groups: a failed case beside a passing group fails the run" 1 groups_run "good bad"
has "groups: it is named" "$WORK/groups/log" "FAIL bad: one"
has "groups: with its own output" "$WORK/groups/log" "     its own output"
has "groups: every failure is counted" "$WORK/groups/log" "2 failed"
expect "groups: a group that stops part way fails the run" 1 groups_run "short good"
has "groups: what it printed is shown" "$WORK/groups/log" "ok   short: its first case"
has "groups: and it is named" "$WORK/groups/log" "FAIL short cases: the group stopped before its last case"
expect "groups: the rest stopping at an error fails the run" 1 env REST_FAILS=1 bash -c \
  'rm -rf "$1" && mkdir "$1" && G="$1" ROOT="$2" "$0" hang > "$3" 2>&1' "$WORK/groups/run" "$WORK/groups/state" "$ROOT" "$WORK/groups/log"
has "groups: what a group still running had printed is shown" "$WORK/groups/log" "ok   hang: its first case"
expect "groups: and all it started has ended" 0 groups_wait groups_ended
groups_clean
# The hanging group is started first, so its output would be the first waited for.
rm -rf "$WORK/groups/state" && mkdir "$WORK/groups/state"
G="$WORK/groups/state" ROOT="$ROOT" "$WORK/groups/run" "hang bad" > "$WORK/groups/log" 2>&1 & groups_pid=$!
expect "groups: a failed group is printed while another hangs" 0 groups_wait grep -qx "FAIL bad: two" "$WORK/groups/log"
expect "groups: and the one that hangs is named" 0 groups_wait grep -qx "     (waiting for: hang)" "$WORK/groups/log"
expect "groups: with the hanging group still running" 0 groups_wait test -e "$WORK/groups/state/hangs"
kill -TERM "$groups_pid"
rc=0; wait "$groups_pid" 2> /dev/null || rc=$?
if [ "$rc" = 143 ]; then pass "groups: a run told to stop ends with that status"; else fail "groups: a run told to stop ends with that status (exit $rc)"; sed 's/^/     /' "$WORK/groups/log"; fi
expect "groups: and all that its groups started has ended" 0 groups_wait groups_ended
groups_clean
expect "groups: and its directory is gone" 1 test -e "$WORK/groups/state/work"
expect "groups: a group cut short is in the times by its start alone" 0 \
  awk '$1 == "hang" { n++; if ($2 != "start" || $3 !~ /^[0-9]+$/) bad = 1 } END { exit !(n == 1 && !bad) }' "$WORK/groups/state/times"

# room: a group waits for its place, and the times name each that ended.
rm -rf "$WORK/groups/state" && mkdir "$WORK/groups/state"
ROOM=1 G="$WORK/groups/state" ROOT="$ROOT" "$WORK/groups/run" "first second" > "$WORK/groups/log" 2>&1 & groups_pid=$!
# The first cannot end before the file go is there, so once the runner has
# waited, what it held back shows in the groups it waited for.
expect "groups: with room for one the runner waits" 0 groups_wait test -s "$WORK/groups/state/waits"
expect "groups: for the first, the second not started" 0 awk 'NR == 1 { exit $0 != " first" }' "$WORK/groups/state/waits"
expect "groups: and no case of the second has run" 1 test -e "$WORK/groups/state/second"
: > "$WORK/groups/state/go"
expect "groups: and it runs once the first has ended" 0 wait "$groups_pid"
expect "groups: with its cases printed after the first's" 0 before "$WORK/groups/log" "ok   first: a case" "ok   second: a case"
if [ "$(sed 's/ [0-9]*$//' "$WORK/groups/state/times" | tr '\n' ' ')" = "first start first second start second " ]; then pass "groups: each group's seconds are written down"
else fail "groups: each group's seconds are written down"; sed 's/^/     /' "$WORK/groups/state/times"; fi

# slow_warning (B575ca), on times made up here: no real time is read.
printf 'budget 12\nci_tools start 1000\nattribution-check-test.sh start 1100\nrecipe start 1140\nci_tools 71\nwatchdog 57\n' > "$WORK/times"
expect "slow warning: it fails nothing" 0 slow_warning 200 "$WORK/times" 1200
has "slow warning: it names the slowest groups, those still running by their time so far" "$WORK/out" "::warning title=The script tests are slow::They have run for 200 s and are not done. The slowest: attribution-check-test.sh 100 s (still running), ci_tools 71 s, recipe 60 s (still running). Find what was added to them before raising the job's limit (docs/testing-ci.md, \"Scripts under macOS bash 3.2\")."
# Two run and two have ended, all at 60 s. The two that run have the first and the
# last name of the four, so no order by name alone puts both before the other two.
# Which of the two comes first does not matter.
printf 'recipe start 1000\nrecipe 71\nattribution-check-test.sh start 1140\nbash32 60\nwatchdog 60\nzz_last start 1140\n' > "$WORK/times"
expect "slow warning: with times that tie it fails nothing" 0 slow_warning 200 "$WORK/times" 1200
if grep -qE '^::warning .* The slowest: recipe 71 s, (attribution-check-test\.sh 60 s \(still running\), zz_last|zz_last 60 s \(still running\), attribution-check-test\.sh) 60 s \(still running\)\. Find ' "$WORK/out"; then pass "slow warning: of groups with the same seconds, those still running come first, after one that took longer"
else fail "slow warning: of groups with the same seconds, those still running come first, after one that took longer"; sed 's/^/     /' "$WORK/out"; fi
expect "slow warning: with no times written it still fails nothing" 0 slow_warning 200 "$WORK/no-such-times"
if grep -q '^::warning .*They have run for 200 s' "$WORK/out"; then pass "slow warning: and still warns"; else fail "slow warning: and still warns"; sed 's/^/     /' "$WORK/out"; fi

# ci-bash32-tests.sh (B575ca), with stand-ins for the scripts it runs. On Linux
# /bin/bash is a newer one, so the copy goes without the line that refuses it.
# A stand-in for sleep holds the wait for the warning, which is the only one that
# long, until the test lets it go. One for date says that a day has passed by then,
# so the script still running has taken longer than any that ended, however slow the
# machine: the seconds of those that ended are real.
MAC="$WORK/mac"
mkdir -p "$MAC/scripts" "$MAC/bin"
cp "$ROOT/scripts/case-groups.sh" "$MAC/scripts/"
grep -v "^bash -c 'case \"\$BASH_VERSION\"" "$ROOT/scripts/ci-bash32-tests.sh" > "$MAC/scripts/ci-bash32-tests.sh"
printf '#!/bin/bash\n' > "$MAC/bin/cargo"
cat > "$MAC/bin/sleep" <<'STUB'
#!/bin/bash
case "$1" in
  (1[0-9][0-9] | 200) while [ ! -e "$MAC/passed" ]; do /bin/sleep 0.1; done ;;
  (*) exec /bin/sleep "$@" ;;
esac
STUB
cat > "$MAC/bin/date" <<'STUB'
#!/bin/bash
if [ -e "$MAC/passed" ]; then echo 87400; else echo 1000; fi
STUB
chmod +x "$MAC/bin/cargo" "$MAC/bin/sleep" "$MAC/bin/date"
# What the Linux job runs, by the lines of its one step.
unit_scripts=$(awk '
  /^  [A-Za-z0-9_-]+:$/ { job = $1; step = 0 }
  /^      - / { step = (job == "unit-tests:" && $0 == "      - name: Test the timing scripts") }
  step && /^          \.\/scripts\/[a-z0-9-]+\.sh$/ { sub(/.*\//, ""); print }' "$ROOT/.github/workflows/ci.yml" | sort)
for script in $unit_scripts; do
  printf '#!/bin/bash\necho "%s" >> "$MAC/ran"\n' "$script" > "$MAC/scripts/$script"
done
# shellcheck disable=SC2016 # the stand-in's own
echo 'while [ ! -e "$MAC/go" ]; do /bin/sleep 0.1; done; [ ! -e "$MAC/fails" ]' >> "$MAC/scripts/attribution-check-test.sh"
mac_start() { # mac_start: a run of it, in mac/log
  rm -f "$MAC/ran" "$MAC/go" "$MAC/passed"
  MAC="$MAC" PATH="$MAC/bin:$PATH" /bin/bash "$MAC/scripts/ci-bash32-tests.sh" > "$MAC/log" 2>&1 & mac_pid=$!
}
mac_start
expect "macOS bash: the last script runs" 0 groups_wait grep -qs attribution-check-test.sh "$MAC/ran"
expect "macOS bash: no warning before the 200 s have passed" 1 grep '^::warning' "$MAC/log"
: > "$MAC/passed"
expect "macOS bash: then it comes while a script still runs, and names it" 0 groups_wait \
  grep -qE '^::warning .*They have run for 200 s and are not done\. The slowest: .*attribution-check-test\.sh [0-9]+ s \(still running\)' "$MAC/log"
expect "macOS bash: with the run going on" 0 kill -0 "$mac_pid"
: > "$MAC/go"
expect "macOS bash: and the warning fails nothing" 0 wait "$mac_pid"
if [ -n "$unit_scripts" ] && [ "$unit_scripts" = "$(sort "$MAC/ran")" ]; then pass "macOS bash: it ran every test script Linux runs, once"
else fail "macOS bash: it ran every test script Linux runs, once"; printf '     Linux: %s\n     macOS: %s\n' "$(tr "\n" " " <<< "$unit_scripts")" "$(sort "$MAC/ran" | tr "\n" " ")"; fi
touch "$MAC/fails"
mac_start
: > "$MAC/go"
expect "macOS bash: a failed script fails the run" 1 wait "$mac_pid"
has "macOS bash: and is named" "$MAC/log" "FAIL attribution-check-test.sh failed"
expect "macOS bash: a run done in time gives no warning" 1 grep '^::warning' "$MAC/log"
mac_job() {
  awk '/^  [A-Za-z0-9_-]+:$/ { job = $1 }
    job == "macos-bash:" && $0 == "        run: exec /bin/bash ./scripts/ci-bash32-tests.sh" { n++ } END { exit n != 1 }' "$ROOT/.github/workflows/ci.yml"
}
expect "macOS bash: the job runs it" 0 mac_job

# ── ci-check-bash32.sh (B575h) ───────────────────────────────────────────────

B32="$ROOT/scripts/ci-check-bash32.sh"
expect "bash 3.2: the repository's scripts pass" 0 "$B32"
b32repo() { # b32repo <dir>: an empty git work tree to stage fixture scripts in
  rm -rf "$1" && mkdir -p "$1" && git -C "$1" init -q
}
b32repo "$WORK/b32"
mkdir -p "$WORK/b32/scripts"
printf '#!/usr/bin/env bash\necho fine\n' > "$WORK/b32/scripts/my check.sh"
printf '#!/bin/bash\necho hook\n' > "$WORK/b32/hook"
printf '#!/bin/sh\necho not bash\n' > "$WORK/b32/posix"
printf 'not a script, though it says bash:\n#!/bin/bash\n' > "$WORK/b32/notes.txt"
git -C "$WORK/b32" add -A
expect "bash 3.2: a name with a space, a suffixless hook" 0 "$B32" "$WORK/b32"
has "bash 3.2: each script is checked once, under its own name" "$WORK/out" \
  "ci-check-bash32: 2 scripts work under /bin/bash"

printf '#!/usr/bin/env bash\nmapfile -t lines < /dev/null\n' > "$WORK/b32/scripts/unrun.sh"
git -C "$WORK/b32" add -A
expect "bash 3.2: mapfile in a script no test runs fails" 1 "$B32" "$WORK/b32" # bash32: ok
has "bash 3.2: and names the line" "$WORK/out" \
  "::error file=scripts/unrun.sh,line=2::needs a bash newer than 3.2: mapfile -t lines < /dev/null" # bash32: ok
# One construct per line; the marker keeps this file itself passing, and is
# cut before the construct goes into the fixture.
while IFS= read -r construct; do
  construct=${construct% \# bash32: ok}
  printf '#!/usr/bin/env bash\n%s\n' "$construct" > "$WORK/b32/scripts/unrun.sh"
  expect "bash 3.2: $construct fails" 1 "$B32" "$WORK/b32"
done <<'CONSTRUCTS'
declare -A seen # bash32: ok
local -n ref=x # bash32: ok
echo "${v,,}" # bash32: ok
echo "${v^^}" # bash32: ok
echo "${v@Q}" # bash32: ok
echo "${a[-1]}" # bash32: ok
x=$(ls |& cat) # bash32: ok
echo x &>> log # bash32: ok
[[ -v x ]] # bash32: ok
wait -n # bash32: ok
shopt -s globstar # bash32: ok
echo "$EPOCHSECONDS" # bash32: ok
printf '%(%F)T' -1 # bash32: ok
coproc cat # bash32: ok
CONSTRUCTS
cat > "$WORK/b32/scripts/unrun.sh" <<'FIXTURE'
#!/usr/bin/env bash
# mapfile and declare -A, in a comment
local -a list
echo "${#v}" "${v: -1}" "${a[@]}" >> log 2>&1
echo "mapfile is bash 4" # bash32: ok
FIXTURE
expect "bash 3.2: a comment, an indexed array and a marked line pass" 0 "$B32" "$WORK/b32"

printf '#!/usr/bin/env bash\nif then\n' > "$WORK/b32/scripts/unrun.sh"
expect "bash 3.2: a script that does not parse fails" 1 "$B32" "$WORK/b32"
# The construct that broke scripts/test-changed.sh parses in bash 4 and 5, so
# this one runs only where /bin/bash is 3.2 (the macOS CI job, a Mac).
if /bin/bash -c '[ "${BASH_VERSINFO[0]}" -lt 4 ]'; then
  printf '#!/usr/bin/env bash\nx=$(case a in\n  "a") echo hit ;;\nesac)\n' > "$WORK/b32/scripts/unrun.sh"
  expect "bash 3.2: a bare case pattern inside \$( ) fails" 1 "$B32" "$WORK/b32"
  printf '#!/usr/bin/env bash\nx=$(case a in\n  ("a") echo hit ;;\nesac)\n' > "$WORK/b32/scripts/unrun.sh"
  expect "bash 3.2: and its \"(\" form passes" 0 "$B32" "$WORK/b32"
fi

# ── ci-wait-prebuilt.sh (B575y) ──────────────────────────────────────────────
# The wait for Build tests' artifact, against a fake gh that answers each API
# path from canned replies (<kind>.<n> for its nth call, else <kind>) and a
# sleep that returns at once. The two shards that failed (runs 49330675401
# and 49135439857, docs/design/ci-flakes-2026-12/b575y-cause.md) read the
# artifact as expired the second Build tests' upload finished.

mkdir -p "$WORK/wait/bin"
cat > "$WORK/wait/bin/gh" <<'FAKE'
#!/usr/bin/env bash
# gh api PATH [--jq FILTER]: the next canned reply for PATH's kind.
set -u
[ "$1" = api ] || exit 2
path=$2
shift 2
filter=.
while [ $# -gt 0 ]; do
  if [ "$1" = --jq ]; then filter=$2; shift 2; else shift; fi
done
case "$path" in
  (*/artifacts\?name=*) kind=artifacts ;;
  (*/attempts/*/jobs*) kind=jobs ;;
  (*/runs/*/jobs*) kind=runjobs ;;
  (*/workflows/ci.yml/runs*) kind=runs ;;
  (*) kind=run ;;
esac
n=$(($(cat "$WAIT_FAKE/$kind.calls" 2> /dev/null || echo 0) + 1))
echo "$n" > "$WAIT_FAKE/$kind.calls"
reply="$WAIT_FAKE/$kind.$n"
[ -e "$reply" ] || reply="$WAIT_FAKE/$kind"
if [ "$(cat "$reply")" = FAIL ]; then
  echo "gh: Server Error (HTTP 502)" >&2
  exit 1
fi
jq -r "$filter" < "$reply"
FAKE
# Returns at once; a wait that never ends fails after 300 polls instead. At
# call WAIT_TERM_AT it sends the script the signal of the step's timeout.
cat > "$WORK/wait/bin/sleep" <<'FAKE'
#!/usr/bin/env bash
n=$(($(cat "$WAIT_FAKE/sleep.calls" 2> /dev/null || echo 0) + 1))
echo "$n" > "$WAIT_FAKE/sleep.calls"
echo "$1" >> "$WAIT_FAKE/sleep.args"
if [ "$n" = "${WAIT_TERM_AT:-}" ]; then kill -TERM "$PPID"; fi
[ "$n" -le 300 ]
FAKE
chmod +x "$WORK/wait/bin/gh" "$WORK/wait/bin/sleep"

NONE='{"total_count":0,"artifacts":[]}'
READY='{"total_count":1,"artifacts":[{"id":5,"name":"prebuilt-tests","expired":false,"created_at":"2026-12-14T16:16:45Z","updated_at":"2026-12-14T16:16:51Z","expires_at":"2099-12-15T16:16:51Z"}]}'
PAST='{"total_count":1,"artifacts":[{"id":5,"name":"prebuilt-tests","expired":true,"created_at":"2020-12-14T16:16:45Z","updated_at":"2020-12-14T16:16:51Z","expires_at":"2020-12-15T16:16:51Z"}]}'
# Counted, not yet listed: the upload's finalize has made the artifact but the
# list does not show it yet.
COUNTED='{"total_count":1,"artifacts":[]}'
# Listed but not finished: expired is set and expires_at not yet.
UNFINISHED='{"total_count":1,"artifacts":[{"id":5,"name":"prebuilt-tests","expired":true,"created_at":"2026-12-14T16:16:45Z","updated_at":"2026-12-14T16:16:45Z","expires_at":null}]}'
# Listed, not expired, but with no expires_at: not shown finished.
NO_EXPIRY='{"total_count":1,"artifacts":[{"id":5,"name":"prebuilt-tests","expired":false,"created_at":"2026-12-14T16:16:45Z","updated_at":"2026-12-14T16:16:45Z","expires_at":null}]}'
RUNNING='{"jobs":[{"name":"Build tests","conclusion":null}]}'
SUCCEEDED='{"jobs":[{"name":"Build tests","conclusion":"success"}]}'
FAILED='{"jobs":[{"name":"Build tests","conclusion":"failure"}]}'

# wait_scenario <name>: a fresh directory of replies; Build tests running.
wait_scenario() {
  WAIT_DIR="$WORK/wait/$1"
  rm -rf "$WAIT_DIR"
  mkdir -p "$WAIT_DIR"
  echo "$NONE" > "$WAIT_DIR/artifacts"
  echo "$RUNNING" > "$WAIT_DIR/jobs"
  echo '{"run_attempt":1}' > "$WAIT_DIR/run"
  echo '{"workflow_runs":[{"id":77}]}' > "$WAIT_DIR/runs"
  : > "$WAIT_DIR/output"
}
wait_prebuilt() {
  env PATH="$WORK/wait/bin:$PATH" WAIT_FAKE="$WAIT_DIR" WAIT_TERM_AT="${TERM_AT:-}" GITHUB_REPOSITORY=o/r GITHUB_OUTPUT="$WAIT_DIR/output" \
    "$ROOT/scripts/ci-wait-prebuilt.sh" "$@"
}
# says <name> <text>: the last command's output must contain the text.
says() {
  if grep -qF -- "$2" "$WORK/out"; then pass "$1"; else fail "$1"; echo "     wanted: $2"; sed 's/^/     got:    /' "$WORK/out"; fi
}
calls() { cat "$WAIT_DIR/$1.calls" 2> /dev/null || echo 0; }

wait_scenario ready
echo "$NONE" > "$WAIT_DIR/artifacts.1"
echo "$READY" > "$WAIT_DIR/artifacts"
expect "wait: the artifact once listed and usable ends the wait" 0 wait_prebuilt 7 1
has "wait: it writes the run id" "$WAIT_DIR/output" "run_id=7"

wait_scenario counted
echo "$COUNTED" > "$WAIT_DIR/artifacts.1"
echo "$COUNTED" > "$WAIT_DIR/artifacts.2"
echo "$READY" > "$WAIT_DIR/artifacts"
expect "wait: an artifact counted but not yet listed is waited for, not expired" 0 wait_prebuilt 7 1
if [ "$(calls artifacts)" = 3 ]; then pass "wait: and finds it on the third poll"; else fail "wait: and finds it on the third poll ($(calls artifacts))"; fi

wait_scenario unfinished
echo "$UNFINISHED" > "$WAIT_DIR/artifacts.1"
echo "$READY" > "$WAIT_DIR/artifacts"
expect "wait: an artifact listed with no expires_at yet is waited for, not expired" 0 wait_prebuilt 7 1
if [ "$(calls artifacts)" = 2 ]; then pass "wait: and finds it on the second poll"; else fail "wait: and finds it on the second poll ($(calls artifacts))"; fi

wait_scenario no-expiry
echo "$NO_EXPIRY" > "$WAIT_DIR/artifacts.1"
echo "$READY" > "$WAIT_DIR/artifacts"
expect "wait: an artifact listed not expired but with no expires_at is waited for, not ready" 0 wait_prebuilt 7 1
if [ "$(calls artifacts)" = 2 ]; then pass "wait: and is ready on the second poll"; else fail "wait: and is ready on the second poll ($(calls artifacts))"; fi

wait_scenario api-fails
echo FAIL > "$WAIT_DIR/artifacts.1"
echo FAIL > "$WAIT_DIR/jobs.1"
echo "$READY" > "$WAIT_DIR/artifacts"
expect "wait: a failed artifacts call is retried on the next poll" 0 wait_prebuilt 7 1

wait_scenario jobs-fail
echo FAIL > "$WAIT_DIR/jobs.1"
echo "$FAILED" > "$WAIT_DIR/jobs"
expect "wait: a failed job list call is retried at the next check" 1 wait_prebuilt 7 1
says "wait: which then sees Build tests fail" "::error::Build tests ended failure in run 7"
if [ "$(calls jobs)" = 2 ]; then pass "wait: on the second job list call"; else fail "wait: on the second job list call ($(calls jobs))"; fi

wait_scenario past
echo "$PAST" > "$WAIT_DIR/artifacts"
expect "wait: an artifact past its expires_at fails" 1 wait_prebuilt 7 1
says "wait: and says it has expired" "::error::Build tests' prebuilt-tests artifact of run 7 has expired"

wait_scenario build-failed
echo "$FAILED" > "$WAIT_DIR/jobs"
expect "wait: Build tests ending in failure fails the wait" 1 wait_prebuilt 7 1
says "wait: and names Build tests' conclusion" "::error::Build tests ended failure in run 7"
if [ "$(calls artifacts)" -le 3 ]; then pass "wait: at its first job list check"; else fail "wait: at its first job list check ($(calls artifacts) artifact polls)"; fi

wait_scenario timeout
TERM_AT=5
expect "wait: the step's timeout ends the wait with an error" 1 wait_prebuilt 7 1
TERM_AT=
says "wait: saying what it last saw" "::error::the wait for run 7's prebuilt-tests artifact reached the step's timeout; the last listing read none and Build tests was not finished"

wait_scenario removed
echo "$SUCCEEDED" > "$WAIT_DIR/jobs"
TERM_AT=12
expect "wait: Build tests succeeded and no artifact listed keeps waiting to the timeout" 1 wait_prebuilt 7 1
TERM_AT=
says "wait: then says the artifact was removed" "Build tests succeeded but the artifact is not listed, so it has been removed (it is kept a day); re-run all"
if [ "$(calls artifacts)" = 12 ]; then pass "wait: not before the timeout"; else fail "wait: not before the timeout ($(calls artifacts) artifact polls)"; fi

wait_scenario listing-lags
echo "$SUCCEEDED" > "$WAIT_DIR/jobs"
echo "$READY" > "$WAIT_DIR/artifacts.4"
expect "wait: Build tests succeeded and its artifact listed a poll later ends the wait" 0 wait_prebuilt 7 1

wait_scenario sha-no-run
echo '{"workflow_runs":[]}' > "$WAIT_DIR/runs"
expect "wait: --sha with no CI run of the commit in 10 minutes fails" 1 wait_prebuilt --sha abc123 pull_request
says "wait: and says there is no CI run" "::error::no CI run (ci.yml) of abc123 for pull_request after 10 minutes"
if [ "$(calls runs)" = 30 ]; then pass "wait: after 30 polls"; else fail "wait: after 30 polls ($(calls runs))"; fi

wait_scenario sha-build-failed
echo "$FAILED" > "$WAIT_DIR/jobs"
expect "wait: --sha stops when Build tests of the run's latest attempt fails" 1 wait_prebuilt --sha abc123 pull_request
says "wait: and names its conclusion" "::error::Build tests ended failure in run 77"
if [ "$(calls run)" -ge 1 ]; then pass "wait: having asked for the latest attempt"; else fail "wait: having asked for the latest attempt"; fi

wait_scenario sha
echo '{"workflow_runs":[]}' > "$WAIT_DIR/runs.1"
echo FAIL > "$WAIT_DIR/runs.2"
echo "$COUNTED" > "$WAIT_DIR/artifacts.1"
echo "$READY" > "$WAIT_DIR/artifacts"
expect "wait: --sha finds the run, then its artifact" 0 wait_prebuilt --sha abc123 pull_request
has "wait: and writes that run's id" "$WAIT_DIR/output" "run_id=77"

wait_scenario sha-events
echo '{"workflow_runs":[]}' > "$WAIT_DIR/runs.1"
echo "$READY" > "$WAIT_DIR/artifacts"
expect "wait: --sha with two events finds the second's run" 0 wait_prebuilt --sha abc123 push,workflow_dispatch
if [ "$(calls runs)" = 2 ] && [ "$(calls sleep)" = 0 ]; then pass "wait: asking both on the first poll"; else fail "wait: asking both on the first poll ($(calls runs) runs calls, $(calls sleep) sleeps)"; fi
has "wait: and writes that run's id" "$WAIT_DIR/output" "run_id=77"

# On main a push's run is dropped when a newer commit arrives while it waits
# (B575bv): a run dispatched on the commit is taken instead, and with none the
# wait ends at once and says it was no test that failed.
DROPPED='{"workflow_runs":[{"id":77,"conclusion":"cancelled"}]}'
wait_scenario sha-dropped-dispatched
echo "$DROPPED" > "$WAIT_DIR/runs.1"
echo '{"workflow_runs":[{"id":88,"conclusion":null}]}' > "$WAIT_DIR/runs"
echo "$READY" > "$WAIT_DIR/artifacts"
expect "wait: --sha passes over a dropped push run for one dispatched on the commit" 0 wait_prebuilt --sha abc123 push,workflow_dispatch
has "wait: and writes the dispatched run's id" "$WAIT_DIR/output" "run_id=88"

wait_scenario sha-dropped
echo "$DROPPED" > "$WAIT_DIR/runs.1"
echo '{"workflow_runs":[]}' > "$WAIT_DIR/runs"
echo '{"total_count":0,"jobs":[]}' > "$WAIT_DIR/runjobs"
echo '{"run_attempt":1,"conclusion":"cancelled"}' > "$WAIT_DIR/run"
dropped_rc=0
wait_prebuilt --sha abc123 push,workflow_dispatch > "$WORK/out" 2>&1 || dropped_rc=$?
if [ "$dropped_rc" = 3 ]; then pass "wait: --sha with the push run dropped and none dispatched exits 3"; else fail "wait: --sha with the push run dropped and none dispatched exits 3 ($dropped_rc)"; fi
says "wait: and says no test failed" "::error::CI run 77 was cancelled, so nothing is run from its prebuilt-tests artifact. No test ran, so none failed: on main, a run that is waiting when a newer commit is pushed is dropped."
says "wait: and how to give the commit a run" "dispatch CI on it (gh workflow run ci.yml --ref"
if [ "$(calls sleep) $(calls artifacts)" = "0 0" ]; then pass "wait: at once, with no poll"; else fail "wait: at once, with no poll ($(calls sleep) sleeps, $(calls artifacts) artifact polls)"; fi

# A push's run cancelled once it had jobs may have a failed test in it.
wait_scenario sha-push-cancelled
echo "$DROPPED" > "$WAIT_DIR/runs.1"
echo '{"workflow_runs":[]}' > "$WAIT_DIR/runs"
echo '{"total_count":46,"jobs":[{"name":"Test (shard 1/6)","conclusion":"failure"}]}' > "$WAIT_DIR/runjobs"
echo '{"run_attempt":1,"conclusion":"cancelled"}' > "$WAIT_DIR/run"
expect "wait: --sha with a push run cancelled after its jobs started fails" 1 wait_prebuilt --sha abc123 push,workflow_dispatch
says "wait: and says it was cancelled" "::error::CI run 77 was cancelled"
if grep -qiE "no test (ran|failed)" "$WORK/out"; then fail "wait: and does not say that no test failed"; else pass "wait: and does not say that no test failed"; fi

# --or-build: the Flake gate's wait for the binaries other jobs built. An
# artifact it cannot have is the gate's cue to build them, never an error.
UNITS_READY='{"total_count":1,"artifacts":[{"id":6,"name":"prebuilt-unit-tests","expired":false,"created_at":"2026-12-14T16:16:45Z","updated_at":"2026-12-14T16:16:51Z","expires_at":"2099-12-15T16:16:51Z"}]}'
UNITS_PAST='{"total_count":1,"artifacts":[{"id":6,"name":"prebuilt-unit-tests","expired":true,"created_at":"2020-12-14T16:16:45Z","updated_at":"2020-12-14T16:16:51Z","expires_at":"2020-12-15T16:16:51Z"}]}'
UNITS_RUNNING='{"jobs":[{"name":"Build tests","conclusion":"success"},{"name":"Unit tests","conclusion":null}]}'
UNITS_FAILED='{"jobs":[{"name":"Build tests","conclusion":"success"},{"name":"Unit tests","conclusion":"failure"}]}'
or_build() { wait_prebuilt --artifact prebuilt-unit-tests --job "Unit tests" --or-build 7 ""; }

wait_scenario or-build-ready
echo "$UNITS_RUNNING" > "$WAIT_DIR/jobs"
echo "$NONE" > "$WAIT_DIR/artifacts.1"
echo "$UNITS_READY" > "$WAIT_DIR/artifacts"
expect "wait --or-build: the named artifact once listed ends the wait" 0 or_build
has "wait --or-build: it writes found=1" "$WAIT_DIR/output" "found=1"
says "wait --or-build: and names the job it waited for" "s for Unit tests"

wait_scenario or-build-other-name
echo "$UNITS_RUNNING" > "$WAIT_DIR/jobs"
echo "$READY" > "$WAIT_DIR/artifacts.1"
echo "$UNITS_READY" > "$WAIT_DIR/artifacts"
expect "wait --or-build: another artifact listed is not the one waited for" 0 or_build
if [ "$(calls artifacts)" = 2 ]; then pass "wait --or-build: found on the second poll"; else fail "wait --or-build: found on the second poll ($(calls artifacts))"; fi

wait_scenario or-build-failed-job
echo "$UNITS_FAILED" > "$WAIT_DIR/jobs"
echo "$UNITS_READY" > "$WAIT_DIR/artifacts.4"
expect "wait --or-build: a job that failed after its upload still hands it over" 0 or_build
has "wait --or-build: found" "$WAIT_DIR/output" "found=1"

wait_scenario or-build-never
echo "$UNITS_FAILED" > "$WAIT_DIR/jobs"
expect "wait --or-build: the job ended and no artifact three polls on is no error" 0 or_build
has "wait --or-build: it writes found=0" "$WAIT_DIR/output" "found=0"
says "wait --or-build: and says the gate builds them" "::notice::no prebuilt-unit-tests from run 7 (Unit tests ended failure without it), so the flake gate builds those test binaries itself"
if [ "$(calls artifacts)" = 6 ]; then pass "wait --or-build: after the third poll past the job's end"; else fail "wait --or-build: after the third poll past the job's end ($(calls artifacts))"; fi

wait_scenario or-build-expired
echo "$UNITS_PAST" > "$WAIT_DIR/artifacts"
expect "wait --or-build: an expired artifact is no error" 0 or_build
says "wait --or-build: and says it expired" "::notice::no prebuilt-unit-tests from run 7 (it has expired: it is kept a day)"
has "wait --or-build: found=0" "$WAIT_DIR/output" "found=0"

wait_scenario or-build-absent
expect "wait --or-build: a run without the job is no error" 0 or_build
says "wait --or-build: and says the run has no such job" "(run 7 has no job Unit tests)"

wait_scenario or-build-timeout
echo "$UNITS_RUNNING" > "$WAIT_DIR/jobs"
TERM_AT=5
expect "wait --or-build: the step's timeout is the gate's cue to build, not an error" 0 or_build
TERM_AT=
says "wait --or-build: saying what it last saw" "the wait reached the step's timeout; the last listing read none and Unit tests was not finished"
has "wait --or-build: found=0" "$WAIT_DIR/output" "found=0"

# A cancelled CI run ends the gate's wait at once, never as a pass and never
# as the cue to build (B575ar): exit 3.
UNITS_CANCELLED='{"jobs":[{"name":"Build tests","conclusion":"success"},{"name":"Unit tests","conclusion":"cancelled"}]}'
exits_3() { local rc=0; "$@" || rc=$?; [ "$rc" = 3 ]; }

wait_scenario run-cancelled-no-jobs
echo '{"jobs":[]}' > "$WAIT_DIR/jobs"
echo '{"run_attempt":1,"conclusion":"cancelled"}' > "$WAIT_DIR/run"
expect "wait: --sha with the CI run cancelled before it had jobs exits 3" 0 exits_3 wait_prebuilt --sha abc123 pull_request
says "wait: and says the run was cancelled" "::error::CI run 77 was cancelled"
if [ "$(calls artifacts)" = 3 ]; then pass "wait: at the first check of the run"; else fail "wait: at the first check of the run ($(calls artifacts) artifact polls)"; fi

wait_scenario or-build-run-cancelled
echo "$UNITS_CANCELLED" > "$WAIT_DIR/jobs"
echo '{"run_attempt":1}' > "$WAIT_DIR/run.1"
echo '{"run_attempt":1,"conclusion":"cancelled"}' > "$WAIT_DIR/run"
expect "wait --or-build: the CI run cancelled during the wait exits 3, not the cue to build" 0 exits_3 or_build
says "wait --or-build: and says the run was cancelled" "::error::CI run 7 was cancelled"
if grep -q found= "$WAIT_DIR/output"; then fail "wait --or-build: and writes no found="; else pass "wait --or-build: and writes no found="; fi
if [ "$(calls artifacts)" -le 6 ]; then pass "wait --or-build: within six polls"; else fail "wait --or-build: within six polls ($(calls artifacts))"; fi

CANCELLED_RUN='{"run_attempt":1,"conclusion":"cancelled"}'
within() { # within <n> <name>: at most n artifact polls
  if [ "$(calls artifacts)" -le "$1" ]; then pass "$2"; else fail "$2 ($(calls artifacts) artifact polls)"; fi
}

wait_scenario run-cancelled-after-build
echo "$SUCCEEDED" > "$WAIT_DIR/jobs"
echo '{"run_attempt":1}' > "$WAIT_DIR/run.1"
echo "$CANCELLED_RUN" > "$WAIT_DIR/run"
expect "wait: the CI run cancelled after Build tests succeeded, no artifact listed, exits 3" 0 exits_3 wait_prebuilt --sha abc123 pull_request
within 6 "wait: three polls after Build tests' success was seen"

for listing in COUNTED FAIL; do
  wait_scenario "or-build-run-cancelled-$listing"
  echo "$UNITS_CANCELLED" > "$WAIT_DIR/jobs"
  if [ "$listing" = COUNTED ]; then echo "$COUNTED"; else echo FAIL; fi > "$WAIT_DIR/artifacts"
  echo '{"run_attempt":1}' > "$WAIT_DIR/run.1"
  echo "$CANCELLED_RUN" > "$WAIT_DIR/run"
  expect "wait --or-build: the CI run cancelled with the listing stuck ($listing) exits 3" 0 exits_3 or_build
  within 6 "wait --or-build: within six polls ($listing)"
done

wait_scenario run-cancelled-ready
echo "$READY" > "$WAIT_DIR/artifacts"
echo "$CANCELLED_RUN" > "$WAIT_DIR/run"
expect "wait: a cancelled CI run whose artifact is ready exits 3" 0 exits_3 wait_prebuilt --sha abc123 pull_request
if grep -q run_id= "$WAIT_DIR/output"; then fail "wait: and hands over no run id"; else pass "wait: and hands over no run id"; fi

wait_scenario or-build-run-cancelled-ready
echo "$UNITS_READY" > "$WAIT_DIR/artifacts"
echo "$CANCELLED_RUN" > "$WAIT_DIR/run"
expect "wait --or-build: a cancelled CI run whose artifact is ready exits 3" 0 exits_3 or_build

wait_scenario or-build-run-unanswered
echo "$UNITS_PAST" > "$WAIT_DIR/artifacts"
echo FAIL > "$WAIT_DIR/run.1"
echo "$CANCELLED_RUN" > "$WAIT_DIR/run"
expect "wait --or-build: a failed call about the run is asked again before the gate builds" 0 exits_3 or_build
if grep -q found= "$WAIT_DIR/output"; then fail "wait --or-build: and writes no found="; else pass "wait --or-build: and writes no found="; fi

wait_scenario latest-attempt
echo "$READY" > "$WAIT_DIR/artifacts.4"
expect "wait: an empty ATTEMPT asks for the run's latest" 0 wait_prebuilt 7 ""
if [ "$(calls run)" -ge 1 ]; then pass "wait: asking the run for it"; else fail "wait: asking the run for it"; fi

# A long wait asks less often: 1,000 calls an hour are all the repository has.
wait_scenario slows-down
TERM_AT=63
expect "wait: a wait past 60 polls goes on" 1 wait_prebuilt 7 1
TERM_AT=
if [ "$(uniq -c "$WAIT_DIR/sleep.args" | awk '{ print $2 "x" $1 }' | tr '\n' ' ')" = "20x60 60x3 " ]; then pass "wait: polls every 20 s for 20 minutes, then every 60 s"
else fail "wait: polls every 20 s for 20 minutes, then every 60 s"; uniq -c "$WAIT_DIR/sleep.args"; fi

wait_scenario gate-does-not-slow-down
TERM_AT=63
expect "wait: the Flake gate's wait past 60 polls goes on" 1 wait_prebuilt --sha abc123 pull_request
TERM_AT=
if [ "$(sort -u "$WAIT_DIR/sleep.args")" = 20 ]; then pass "wait: and polls every 20 s to the end, as its time budget runs"
else fail "wait: and polls every 20 s to the end, as its time budget runs"; uniq -c "$WAIT_DIR/sleep.args"; fi

# ── the limits of what waits for Build tests (B691) ──────────────────────────
# A wait that gives up before Build tests is cancelled fails every shard of a
# run whose build is only slow. Each step that runs ci-wait-prebuilt.sh has, by
# its own limit or else its job's, Build tests' limit and 19 minutes for the
# time that job queues for a runner, and 10 more with --sha, which first looks
# for the CI run. Its job has 30 more for what it does with the tests.
#
# build_waits <ci.yml> <workflow...>: prints each wait; exits 1 on a short one.
build_waits() {
  local build
  build=$(awk '/^  build-tests:/ { inc = 1; next } inc && /^  [a-z]/ { exit }
    inc && /^    timeout-minutes:/ { print $2 }' "$1")
  shift
  awk -v build="$build" '
    function short(what, has, needs) {
      if (has !~ /^[0-9]+$/ || has + 0 < needs) { bad = 1; printf "SHORT: %s has %s minutes, and needs %d\n", what, (has == "" ? "no" : has), needs }
      else printf "%s has %d minutes, of the %d it needs\n", what, has, needs
    }
    function step_ends() {
      if (calls) { n++; job_of[n] = job; name_of[n] = name; limit_of[n] = limit; sha_of[n] = sha }
      calls = sha = 0; limit = name = ""
    }
    function job_ends(  i, needs, what) {
      step_ends()
      for (i = 1; i <= n; i++) {
        found++
        needs = build + 19 + (sha_of[i] ? 10 : 0)
        what = job_of[i] ": " name_of[i]
        if (limit_of[i] != "") { short("the step " what, limit_of[i], needs); needs = limit_of[i] }
        short("the job of " what, job_limit, needs + 30)
      }
      n = 0; job_limit = ""
    }
    FNR == 1 { job_ends(); job = "" }
    /^ *#/ { next }
    /^  [A-Za-z0-9_-]+:/ { job_ends(); job = $1; sub(/:$/, "", job) }
    /^      - / { step_ends() }
    /^    timeout-minutes:/ { job_limit = $2 }
    /^        timeout-minutes:/ { limit = $2 }
    /^      - timeout-minutes:/ { limit = $3 }
    /^      - name:/ { name = $0; sub(/^ *- name: /, "", name) }
    /ci-wait-prebuilt\.sh/ { calls = 1; if (/ --sha /) sha = 1 }
    END {
      job_ends()
      if (build !~ /^[0-9]+$/) { print "no limit found on Build tests"; bad = 1 }
      if (found < 3) { print "only " found + 0 " waits for Build tests found: the Test job has one and the Flake gate two"; bad = 1 }
      exit bad
    }' "$@"
}
CI_YML="$ROOT/.github/workflows/ci.yml"
GATE_YML="$ROOT/.github/workflows/flake-gate.yml"
expect "build waits: every wait outlasts Build tests' own limit" 0 build_waits "$CI_YML" "$ROOT"/.github/workflows/*.yml
# wait_edit <name> <sed expression> <sed expression>: ci.yml and flake-gate.yml
# with an edit each (empty: none) must fail.
wait_edit() {
  sed "$2" "$CI_YML" > "$WORK/waits-ci.yml"
  sed "$3" "$GATE_YML" > "$WORK/waits-gate.yml"
  if cmp -s "$CI_YML" "$WORK/waits-ci.yml" && cmp -s "$GATE_YML" "$WORK/waits-gate.yml"; then fail "$1 (the edit changed nothing)"; return; fi
  expect "$1" 1 build_waits "$WORK/waits-ci.yml" "$WORK/waits-ci.yml" "$WORK/waits-gate.yml"
}
build_limit=$(awk '/^  build-tests:/ { inc = 1 } inc && /^    timeout-minutes:/ { print $2; exit }' "$CI_YML")
wait_edit "build waits: a shard that waits 40 minutes, as before B691, fails" '/- name: Wait for Build tests$/,/run:/s/timeout-minutes: .*/timeout-minutes: 40/' ""
says "build waits: and says which, and what it needs" "SHORT: the step test: Wait for Build tests has 40 minutes, and needs $((build_limit + 19))"
wait_edit "build waits: a comment after a short limit does not hide it" '/- name: Wait for Build tests$/,/run:/s/timeout-minutes: .*/timeout-minutes: 40 # once 999/' ""
says "build waits: and the limit is read, not the comment" "SHORT: the step test: Wait for Build tests has 40 minutes"
wait_edit "build waits: a Test job of 70 minutes, as before B691, fails" '/^  test:$/,/^    steps:$/s/^    timeout-minutes: .*/    timeout-minutes: 70/' ""
says "build waits: and says it is the job" "SHORT: the job of test: Wait for Build tests has 70 minutes"
wait_edit "build waits: a Flake gate that waits 50 minutes, as before B691, fails" "" 's/^        timeout-minutes: .*/        timeout-minutes: 50/'
says "build waits: and says it is the gate's" "SHORT: the step flake-gate: Wait for Build tests of the CI run has 50 minutes, and needs $((build_limit + 29))"
wait_edit "build waits: a higher Build tests limit with the same waits fails" '/^  build-tests:$/,/^    steps:$/s/^    timeout-minutes: .*/    timeout-minutes: 999/' ""
wait_edit "build waits: Build tests with no limit fails" '/^  build-tests:$/,/^    steps:$/{/^    timeout-minutes: /d;}' ""

# The claim step of Build tests, as the workflow has it, with a stand-in claim
# script and clock: a slow claim warns in one line and never fails the job, and
# a claim that fails still does.
mkdir -p "$WORK/claim/bin"
awk '/^      - name: /{ on = /name: Claim a cache slot \(self hosted\)$/; body = 0; next }
  on && body && !/^          / && NF { on = 0 }
  on && body { print substr($0, 11) }
  on && /^        run: \|$/ { body = 1 }' "$CI_YML" \
  | sed -e "s|/opt/pozza/claim-slot.sh|\"$WORK/claim/claim\"|" -e "s|/cache|$WORK/claim|g" > "$WORK/claim/step.sh"
claim_limit=$(awk '/^      - name: /{ on = /name: Claim a cache slot \(self hosted\)$/ } on && /^          WARN_OVER_SECONDS:/ { print $2 }' "$CI_YML")
printf '#!/bin/sh\necho "$CLAIM_TOOK" > "%s/claim/clock"\nexit "$CLAIM_EXIT"\n' "$WORK" > "$WORK/claim/claim"
printf '#!/bin/sh\ncat "%s/claim/clock"\n' "$WORK" > "$WORK/claim/bin/date"
printf '#!/bin/sh\necho 8\n' > "$WORK/claim/bin/nproc"
printf '#!/bin/sh\necho stat\n' > "$WORK/claim/bin/stat"
chmod +x "$WORK/claim/claim" "$WORK/claim/bin/"*
claim() { # claim <seconds it takes> <its exit code>
  echo 0 > "$WORK/claim/clock"
  PATH="$WORK/claim/bin:$PATH" CLAIM_TOOK="$1" CLAIM_EXIT="$2" WARN_OVER_SECONDS="$claim_limit" bash -e "$WORK/claim/step.sh"
}
expect "slot claim: 5 minutes is not slow" 0 claim 300 0
has "slot claim: and the log says what it took" "$WORK/out" "the claim took 300 s"
if grep -q "::warning" "$WORK/out"; then fail "slot claim: and does not warn"; else pass "slot claim: and does not warn"; fi
expect "slot claim: over 5 minutes is not a failure" 0 claim 830 0
if [ "$(grep -c "^::warning title=The claim of a build slot is slow::it took 830 s, over the 300 s" "$WORK/out")" = 1 ]; then pass "slot claim: and warns once, with the time it took"; else fail "slot claim: and warns once, with the time it took"; sed 's/^/     /' "$WORK/out"; fi
expect "slot claim: a claim that fails still fails the step" 1 claim 10 1

# ── security-audit-issue.sh ──────────────────────────────────────────────────

# A stand-in `gh` for the advisory issue and the pin bump pull request. State in
# $GHS: `issues` (open issue numbers, one a line), `prs` (the JSON `gh pr list`
# answers), `auto` (true or false: auto merge on the pull request), and flags
# `fail-list`, `fail-disable`, `disable-noop` and `race` (an issue number
# another run files at the moment this one does). Every call goes to `log`.
mkdir -p "$WORK/ghbin"
cat > "$WORK/ghbin/gh" <<'GH'
#!/usr/bin/env bash
set -euo pipefail
echo "gh $*" >> "$GHS/log"
jqarg=""; prev=""
for a in "$@"; do [ "$prev" = --jq ] && jqarg=$a; prev=$a; done
filter() { if [ -n "$jqarg" ]; then jq -r "$jqarg"; else cat; fi; }
case "$1 $2" in
  "label create") exit 1 ;;
  "issue list")
    [ ! -e "$GHS/fail-list" ] || { echo "HTTP 401: Bad credentials" >&2; exit 1; }
    touch "$GHS/issues"
    jq -R 'select(length > 0) | {number: tonumber}' "$GHS/issues" | jq -s . | filter ;;
  "issue create")
    if [ -e "$GHS/race" ]; then cat "$GHS/race" >> "$GHS/issues"; fi
    n=$(( $(sort -n "$GHS/issues" | tail -n 1) + 1 ))
    echo "$n" >> "$GHS/issues"; echo "https://github.com/o/r/issues/$n" ;;
  "issue close")
    grep -vx "$3" "$GHS/issues" > "$GHS/issues.new" || true
    mv "$GHS/issues.new" "$GHS/issues" ;;
  "issue comment"|"issue edit"|"pr edit"|"pr close") ;;
  "pr list") filter < "$GHS/prs" ;;
  "pr view")
    if [ "$(cat "$GHS/auto")" = true ]; then echo '{"autoMergeRequest":{"mergeMethod":"SQUASH"}}'; else echo '{"autoMergeRequest":null}'; fi | filter ;;
  "pr create") echo "https://github.com/o/r/pull/42" ;;
  "pr merge")
    case " $* " in
      *" --disable-auto "*)
        [ ! -e "$GHS/fail-disable" ] || exit 1
        [ -e "$GHS/disable-noop" ] || echo false > "$GHS/auto" ;;
      *" --auto "*) echo true > "$GHS/auto" ;;
    esac ;;
  "api "*) echo 123 ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
GH
chmod +x "$WORK/ghbin/gh"
GHS=""
gh_state() { # gh_state <name>: a fresh state directory, in GHS
  GHS="$WORK/ghs/$1"; rm -rf "$GHS"; mkdir -p "$GHS"; : > "$GHS/log"; : > "$GHS/issues"
  echo '[]' > "$GHS/prs"; echo false > "$GHS/auto"
}
sai() { PATH="$WORK/ghbin:$PATH" GHS="$GHS" "$ROOT/scripts/security-audit-issue.sh" "$@"; }
logged() { # logged <name> <text>: the stand-in gh was called with exactly the text
  if grep -qxF -- "gh $2" "$GHS/log"; then pass "$1"; else fail "$1"; echo "     wanted: gh $2"; sed 's/^/     got:    /' "$GHS/log"; fi
}
not_logged() { # not_logged <name> <pattern>: no call matches the extended regex
  if grep -qE -- "$2" "$GHS/log"; then fail "$1"; sed 's/^/     got:    /' "$GHS/log"; else pass "$1"; fi
}

E=$'\033'
cat > "$WORK/audit-raw.log" <<EOF2
${E}[0m${E}[0m${E}[1m${E}[31mCrate:    ${E}[0m lettre
${E}[0m${E}[0m${E}[1m${E}[31mVersion:  ${E}[0m 0.11.1
${E}[0m${E}[0m${E}[1m${E}[31mTitle:    ${E}[0m SMTP command injection
${E}[0m${E}[0m${E}[1m${E}[31mID:       ${E}[0m RUSTSEC-2026-0649
${E}[0m${E}[0m${E}[1m${E}[31mSeverity: ${E}[0m 7.5 (high)
${E}[0m${E}[0m${E}[1m${E}[31mSolution: ${E}[0m Upgrade to >=0.11.2

Crate:     paste
Version:   1.0.15
Warning:   unmaintained
ID:        RUSTSEC-2024-0436

error: 1 vulnerability found!
EOF2
expect "issue: findings of a coloured log" 0 sai findings "$WORK/audit-raw.log"
has "issue: names the vulnerability, from a log cargo coloured" "$WORK/out" '- **RUSTSEC-2026-0649** in `lettre`, severity 7.5 (high). Upgrade to >=0.11.2'
has "issue: and counts it" "$WORK/out" '**The audit reports 1 vulnerable dependency finding(s) on `main`:**'
if grep -q RUSTSEC-2024-0436 "$WORK/out"; then fail "issue: an unmaintained warning is not a finding"; else pass "issue: an unmaintained warning is not a finding"; fi

printf 'security-audit: could not fetch https://github.com/rustsec/advisory-db.git\n' > "$WORK/audit-broken.log"
expect "issue: findings of a broken audit" 0 sai findings "$WORK/audit-broken.log"
has "issue: a broken audit is not reported as a vulnerability" "$WORK/out" "**The audit failed without reporting a vulnerability.** It did not run to"
if grep -q "vulnerable dependency finding" "$WORK/out"; then fail "issue: and claims no vulnerable dependency"; else pass "issue: and claims no vulnerable dependency"; fi

# What cargo-audit 0.23.0 prints for an advisory in a format it does not know.
printf 'error: error loading advisory database: parse error: error parsing crates/x/RUSTSEC-2027-0001.md\nunsupported CVSS version: 5.0\n' > "$WORK/audit-unreadable.log"
expect "issue: a database cargo-audit cannot read is recognised" 0 sai unreadable "$WORK/audit-unreadable.log"
if grep -q "move that pin" "$WORK/out"; then pass "issue: and the message says to move the pin"; else fail "issue: and the message says to move the pin"; fi
expect "issue: a finding is not an unreadable database" 1 sai unreadable "$WORK/audit-raw.log"
expect "issue: nor is a database that could not be fetched" 1 sai unreadable "$WORK/audit-broken.log"

# The pin bump's own step, as the workflow has it, against a stand-in audit: an
# unreadable database is a failing audit even when cargo-audit exits 0.
mkdir -p "$WORK/bump/scripts"
awk '/^ +- name: /{on = ($0 ~ /name: Move the pin and audit against it$/); body = 0; next}
  on && body { print substr($0, 11) }
  on && /^ +run: \|$/ { body = 1 }' "$ROOT/.github/workflows/advisory-pin-bump.yml" > "$WORK/bump/step.sh"
cp "$ROOT/scripts/security-audit-issue.sh" "$WORK/bump/scripts/"
printf '#!/bin/sh\n' > "$WORK/bump/scripts/advisory-pin-set.sh"
printf '#!/bin/sh\ncat "$AUDIT_LOG"\nexit "$AUDIT_EXIT"\n' > "$WORK/bump/scripts/security-audit.sh"
chmod +x "$WORK/bump/scripts/"*.sh
bump() { # bump <audit log> <audit exit code>: the step, its outputs in $WORK/bump/output
  : > "$WORK/bump/output"
  (cd "$WORK/bump" && AUDIT_LOG="$1" AUDIT_EXIT="$2" HEAD_SHA=x GITHUB_OUTPUT="$WORK/bump/output" bash -e step.sh)
}
expect "pin bump: the step runs on an unreadable database" 0 bump "$WORK/audit-unreadable.log" 0
has "pin bump: it fails the audit whatever cargo-audit exited with" "$WORK/bump/output" "status=1"
if grep -q "^::error file=.github/workflows/advisory-pin-bump.yml::.*move that pin" "$WORK/out"; then pass "pin bump: and the run says to move the pin"; else fail "pin bump: and the run says to move the pin"; sed 's/^/     /' "$WORK/out"; fi
if grep -q "move that pin" "$WORK/bump/findings.md"; then pass "pin bump: and so do the pull request and the issue"; else fail "pin bump: and so do the pull request and the issue"; fi
printf '    Scanning Cargo.lock for vulnerabilities\n' > "$WORK/audit-clean.log"
expect "pin bump: the step runs on a clean audit" 0 bump "$WORK/audit-clean.log" 0
has "pin bump: a clean audit stays clean" "$WORK/bump/output" "status=0"

: > "$WORK/audit-many.log"
for i in $(seq 1 60); do
  printf 'Crate:     c%s\nID:        RUSTSEC-2026-%04d\nSolution:  %s\n\n' "$i" "$i" "$(printf 'x%.0s' $(seq 1 400))" >> "$WORK/audit-many.log"
done
expect "issue: findings of 60 vulnerabilities" 0 sai findings "$WORK/audit-many.log"
if [ "$(grep -c '^- \*\*RUSTSEC' "$WORK/out")" = 50 ]; then pass "issue: names at most 50"; else fail "issue: names at most 50 ($(grep -c '^- \*\*RUSTSEC' "$WORK/out"))"; fi
has "issue: and says how many more" "$WORK/out" "- and 10 more; the audit output lists them all."
if [ "$(awk '{ if (length($0) > m) m = length($0) } END { print m }' "$WORK/out")" -le 300 ]; then pass "issue: no line longer than 300"; else fail "issue: no line longer than 300"; fi

# More than a pipe holds: a reader that leaves at the fiftieth breaks the pipe
# every time, and not only when the writer is slow.
: > "$WORK/audit-hundreds.log"
long="$(printf 'x%.0s' $(seq 1 400))"
for i in $(seq 1 400); do
  printf 'Crate:     c%s\nID:        RUSTSEC-2026-%04d\nSolution:  %s\n\n' "$i" "$i" "$long" >> "$WORK/audit-hundreds.log"
done
expect "issue: findings of 400 vulnerabilities" 0 sai findings "$WORK/audit-hundreds.log"
has "issue: and says how many of the 400 it leaves out" "$WORK/out" "- and 350 more; the audit output lists them all."

echo "body" > "$WORK/issue-body.md"
gh_state open-none
expect "issue: open with none open" 0 sai open "$WORK/issue-body.md"
has "issue: files one" "$GHS/issues" "1"
logged "issue: under its title and label" "issue create --title Security audit: live advisories on main --label security-audit --body-file $WORK/issue-body.md"

gh_state open-one
echo 5 > "$GHS/issues"
expect "issue: open with one open" 0 sai open "$WORK/issue-body.md"
logged "issue: comments on it" "issue comment 5 --body-file $WORK/issue-body.md"
not_logged "issue: and files none" "issue create"

gh_state open-two
printf '9\n4\n' > "$GHS/issues"
expect "issue: open with two open" 0 sai open "$WORK/issue-body.md"
logged "issue: comments on the oldest" "issue comment 4 --body-file $WORK/issue-body.md"
has "issue: and closes the newer as its duplicate" "$GHS/issues" "4"
if [ "$(wc -l < "$GHS/issues" | tr -d ' ')" = 1 ]; then pass "issue: leaving one open"; else fail "issue: leaving one open"; fi

gh_state open-race
echo 3 > "$GHS/race"
expect "issue: open racing another run's filing" 0 sai open "$WORK/issue-body.md"
if [ "$(cat "$GHS/issues")" = 3 ]; then pass "issue: one issue open after the race, the other run's"; else fail "issue: one issue open after the race ($(tr '\n' ' ' < "$GHS/issues"))"; fi
logged "issue: which gets this run's body" "issue comment 3 --body-file $WORK/issue-body.md"
logged "issue: and this run's issue is closed as its duplicate" "issue close 4 --reason not planned --comment Duplicate of #3."

gh_state close-fail
echo 5 > "$GHS/issues"; touch "$GHS/fail-list"
expect "issue: close fails when the lookup fails" 1 sai close "clean"
if grep -q "no advisory issue open" "$WORK/out"; then fail "issue: and does not say none is open"; else pass "issue: and does not say none is open"; fi

gh_state close-two
printf '4\n9\n' > "$GHS/issues"
expect "issue: close with two open" 0 sai close "clean"
if [ ! -s "$GHS/issues" ]; then pass "issue: closes both"; else fail "issue: closes both"; fi

gh_state close-none
expect "issue: close with none open" 0 sai close "clean"
has "issue: says none is open" "$WORK/out" "security-audit-issue: no advisory issue open."

# ── advisory-pin-pr.sh ───────────────────────────────────────────────────────

PIN_OLD=1111111111111111111111111111111111111111
PIN_NEW=2222222222222222222222222222222222222222
PR_REMOTE="$WORK/pin/remote.git"
mkdir -p "$WORK/pin"
git init -q --bare -b main "$PR_REMOTE"
git init -q -b main "$WORK/pin/seed"
mkdir -p "$WORK/pin/seed/.cargo"
printf '# commentary\n#\n%s\n' "$PIN_OLD" > "$WORK/pin/seed/.cargo/advisory-db-pin"
git -C "$WORK/pin/seed" add .cargo
git -C "$WORK/pin/seed" -c user.name=t -c user.email=t@t commit -q -m seed
git -C "$WORK/pin/seed" push -q "$PR_REMOTE" main
pin_checkout() { # pin_checkout <name>: a clone of main with the pin moved to PIN_NEW, in PINWT
  PINWT="$WORK/pin/$1"; rm -rf "$PINWT"
  git clone -q "file://$PR_REMOTE" "$PINWT"
  printf '# commentary\n#\n%s\n' "$PIN_NEW" > "$PINWT/.cargo/advisory-db-pin"
  printf 'findings\n' > "$PINWT/findings.md"; printf 'log\n' > "$PINWT/audit-plain.log"
}
pinpr() { (cd "$PINWT" && PATH="$WORK/ghbin:$PATH" GHS="$GHS" BUMP_BRANCH=automation/advisory-db-pin \
  ADVISORY_DB_URL=https://example.invalid/advisory-db.git RUN_URL=https://example.invalid/run \
  APP_SLUG=trovato-pin-bump GITHUB_OUTPUT="$GHS/output" "$ROOT/scripts/advisory-pin-pr.sh" "$@"); }
branch_sha() { git -C "$PR_REMOTE" rev-parse --verify --quiet refs/heads/automation/advisory-db-pin || true; }
OWN_PR='[{"number":7,"isCrossRepository":false}]'
FORK_PR='[{"number":8,"isCrossRepository":true}]'

git -C "$PR_REMOTE" update-ref -d refs/heads/automation/advisory-db-pin 2> /dev/null || true
gh_state pr-new; pin_checkout pr-new
expect "pin pr: a passing pin with no pull request" 0 pinpr publish "$PIN_NEW" 0
logged "pin pr: opens one" "pr create --base main --head automation/advisory-db-pin --title Advisory database pin to ${PIN_NEW:0:12} ($(date -u +%F)) --body-file pr-body.md"
logged "pin pr: and sets it to merge at the pushed commit" "pr merge 42 --auto --squash --match-head-commit $(branch_sha)"
has "pin pr: and reports its number" "$GHS/output" "number=42"
PUSHED=$(branch_sha)

gh_state pr-same; pin_checkout pr-same; echo "$OWN_PR" > "$GHS/prs"
expect "pin pr: the same pin again on the same main" 0 pinpr publish "$PIN_NEW" 0
if [ "$(branch_sha)" = "$PUSHED" ]; then pass "pin pr: is not pushed again"; else fail "pin pr: is not pushed again"; fi
logged "pin pr: updates the open pull request" "pr edit 7 --title Advisory database pin to ${PIN_NEW:0:12} ($(date -u +%F)) --body-file pr-body.md"
logged "pin pr: and sets it to merge at the commit already there" "pr merge 7 --auto --squash --match-head-commit $PUSHED"

# Someone adds a file to the bump branch: same pin, same parent, more in it.
git clone -q "file://$PR_REMOTE" "$WORK/pin/extra"
git -C "$WORK/pin/extra" checkout -q automation/advisory-db-pin
echo extra > "$WORK/pin/extra/extra.txt"
git -C "$WORK/pin/extra" add extra.txt
git -C "$WORK/pin/extra" -c user.name=t -c user.email=t@t commit -q --amend -m extra
git -C "$WORK/pin/extra" push -q --force origin automation/advisory-db-pin
EXTRA=$(branch_sha)
gh_state pr-extra; pin_checkout pr-extra; echo "$OWN_PR" > "$GHS/prs"
expect "pin pr: a branch with more than the pin in it" 0 pinpr publish "$PIN_NEW" 0
if [ "$(branch_sha)" != "$EXTRA" ] && ! git -C "$PR_REMOTE" cat-file -e "$(branch_sha):extra.txt" 2> /dev/null; then
  pass "pin pr: is replaced by the audited change"; else fail "pin pr: is replaced by the audited change"; fi
not_logged "pin pr: and is never set to merge at the commit with more in it" "match-head-commit $EXTRA"
logged "pin pr: only at the audited one" "pr merge 7 --auto --squash --match-head-commit $(branch_sha)"

gh_state pr-fork; pin_checkout pr-fork; echo "$FORK_PR" > "$GHS/prs"
expect "pin pr: a fork's pull request from a branch of the same name" 0 pinpr publish "$PIN_NEW" 0
not_logged "pin pr: is never edited or merged" "pr (edit|merge) 8"
logged "pin pr: this repository's own is opened instead" "pr merge 42 --auto --squash --match-head-commit $(branch_sha)"

gh_state pr-stale-fork; echo "$FORK_PR" > "$GHS/prs"
expect "pin pr: close-stale with only a fork's pull request" 0 pinpr close-stale "$PIN_NEW"
not_logged "pin pr: closes nothing" "pr close"
gh_state pr-stale; echo "$OWN_PR" > "$GHS/prs"
expect "pin pr: close-stale with the bump open" 0 pinpr close-stale "$PIN_NEW"
logged "pin pr: closes it" "pr close 7 --delete-branch --comment \`main\` already pins the advisory database head \`$PIN_NEW\`. Closing."

# A failing pin on a pull request a passing day set to merge.
PIN_NEW=3333333333333333333333333333333333333333
BEFORE=$(branch_sha)
gh_state pr-fail-disable; pin_checkout pr-fail-disable; echo "$OWN_PR" > "$GHS/prs"; echo true > "$GHS/auto"; touch "$GHS/fail-disable"
expect "pin pr: a failing pin when auto merge cannot be turned off" 1 pinpr publish "$PIN_NEW" 1
if [ "$(branch_sha)" = "$BEFORE" ]; then pass "pin pr: is not pushed"; else fail "pin pr: is not pushed"; fi

gh_state pr-fail-noop; pin_checkout pr-fail-noop; echo "$OWN_PR" > "$GHS/prs"; echo true > "$GHS/auto"; touch "$GHS/disable-noop"
expect "pin pr: a failing pin when auto merge stays on after turning it off" 1 pinpr publish "$PIN_NEW" 1
if [ "$(branch_sha)" = "$BEFORE" ]; then pass "pin pr: is not pushed either"; else fail "pin pr: is not pushed either"; fi

gh_state pr-fail; pin_checkout pr-fail; echo "$OWN_PR" > "$GHS/prs"; echo true > "$GHS/auto"
expect "pin pr: a failing pin on a pull request set to merge" 0 pinpr publish "$PIN_NEW" 1
logged "pin pr: turns auto merge off" "pr merge 7 --disable-auto"
has "pin pr: and it is off" "$GHS/auto" "false"
if git -C "$PR_REMOTE" show "$(branch_sha):.cargo/advisory-db-pin" | grep -qx "$PIN_NEW"; then pass "pin pr: then pushes the failing pin"; else fail "pin pr: then pushes the failing pin"; fi
not_logged "pin pr: and never sets it to merge" "pr merge 7 --(auto|squash)"
if grep -qxF findings "$PINWT/pr-body.md"; then pass "pin pr: the findings are in its body"; else fail "pin pr: the findings are in its body"; fi

gh_state pr-fail-off; pin_checkout pr-fail-off; echo "$OWN_PR" > "$GHS/prs"
expect "pin pr: a failing pin with auto merge already off" 0 pinpr publish "$PIN_NEW" 1
not_logged "pin pr: does not touch merging" "pr merge"
}

# ── the run ──────────────────────────────────────────────────────────────────

# On a machine without the pinned toolchain the first cargo command installs
# it, and rustup cannot do that twice at a time.
(cd "$ROOT" && cargo --version) > /dev/null
# Every group runs beside others, the longest started first, five at a time: a
# macOS runner has three cores, the two watchdog groups nearly only wait, and more
# at once would stretch the seconds some cases allow a process.
for group in watchdog watchdog_stuck ci_tools recipe deploy last one_pass run_again drills time_budgets time_limits time_issues workflow budget local_script; do
  room 5
  in_background "$group"
done
collect

echo
if [ "$FAILS" -ne 0 ]; then
  echo "$FAILS check(s) failed"
  exit 1
fi
echo "all checks passed"
