#!/usr/bin/env bash
#
# One unit test step of CI's `unit` job: run nextest under the `ci` profile and
# keep its JUnit report under a name of its own, for the slow test budget.
#
#   ./scripts/ci-unit-tests.sh <report name> <cargo nextest run arguments>...
#   ./scripts/ci-unit-tests.sh unit-lib --workspace --lib
#
# Every nextest step in that job writes its report to the same path,
# target/nextest/ci/junit.xml. So the report is deleted before the run, and a
# run that wrote none (a build that failed before any test ran) leaves its
# named copy missing, which the budget step fails on. Copying whatever was at
# the path would have kept the previous step's report under this step's name,
# and the budget would have checked those tests twice and these not at all.
#
# The step's exit status is nextest's, or 1 when it passed and wrote no report.
set -uo pipefail

NAME="${1:?usage: $0 <report name> <cargo nextest run arguments>...}"
shift
REPORT="${NEXTEST_JUNIT:-target/nextest/ci/junit.xml}"
OUT_DIR="${TIMINGS_DIR:-target/ci-timings}"

mkdir -p "$OUT_DIR"
rm -f "$REPORT" "$OUT_DIR/$NAME.xml"

rc=0
cargo nextest run --no-fail-fast --profile ci "$@" || rc=$?

if [ -s "$REPORT" ]; then
  cp "$REPORT" "$OUT_DIR/$NAME.xml"
else
  echo "::error::cargo nextest run $* wrote no JUnit report at $REPORT"
  [ "$rc" -ne 0 ] || rc=1
fi
exit "$rc"
