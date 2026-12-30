#!/usr/bin/env bash
#
# Runs the rollback proof (docs/design/upgrades-and-probes.md, "Proof of
# rollback in CI") from the test programs Build tests built, and holds it to its
# evidence.
#
#   ci-rollback-test.sh <manifest> <log>
#
# <manifest> is the one scripts/ci-test-shard.sh PREBUILD wrote; the test is
# one of the kernel's, so it is in the bundle the manifest names for its target.
# TROVATO_PREVIOUS_BIN and TROVATO_PREVIOUS_ROOT reach the test as they are.
set -euo pipefail

manifest=${1:?usage: ci-rollback-test.sh <manifest> <log>}
log=${2:?usage: ci-rollback-test.sh <manifest> <log>}
target=zero_downtime_test
test=previous_release_serves_on_this_schema
ROOT=$(cd "$(dirname "$0")/.." && pwd)
KERNEL_DIR="${KERNEL_DIR:-$ROOT/crates/kernel}"

if [ ! -x "${TROVATO_PREVIOUS_BIN:-}" ]; then
  echo "::error::TROVATO_PREVIOUS_BIN names no program: '${TROVATO_PREVIOUS_BIN:-}'"
  exit 1
fi
[ -r "$manifest" ] || { echo "::error::cannot read the prebuilt manifest $manifest"; exit 1; }
exe=$(awk -v t="$target" '$1 == "module" && $2 == t { print $3; exit }' "$manifest")
if [ -z "$exe" ] || [ ! -x "$exe" ]; then
  echo "::error::the prebuilt manifest $manifest names no program holding $target: '$exe'"
  exit 1
fi

# In the package's directory with CARGO_MANIFEST_DIR, as cargo runs a test.
(cd "$KERNEL_DIR" && CARGO_MANIFEST_DIR="$KERNEL_DIR" "$exe" --exact "$target::$test" --nocapture) 2>&1 | tee "$log"

# The test skips itself without TROVATO_PREVIOUS_BIN, and a renamed test
# matches nothing; either would pass silently. Its last line of evidence must
# be there: the previous binary served and logged in, or, for a branch adding an
# `_incompatible_` kernel migration the previous release lacks, it refused to
# start on the new schema.
if ! grep -qE "previous binary: (POST /user/login/json -> 200|refused the newer incompatible schema)" "$log"; then
  echo "::error::the rollback test passed without its evidence: $target::$test was renamed, or skipped itself"
  exit 1
fi
