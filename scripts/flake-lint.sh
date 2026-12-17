#!/usr/bin/env bash
#
# The flake lint: a test that skips when a service is missing with no switch
# that makes CI fail instead. The `flake-lint` binary of crates/ci-tools (src/flake_lint.rs)
# has the rules; the allowed lines are in scripts/flake-lint-allowlist.txt.
set -euo pipefail
command -v cargo > /dev/null || { echo "the flake lint needs cargo" >&2; exit 2; }
# Built once and run directly (scripts/ci-tools-bin.sh); a failed build
# exits 101, as `cargo run` did.
# shellcheck source=scripts/ci-tools-bin.sh
. "$(dirname "$0")/ci-tools-bin.sh"
ci_tools_build || exit 101
exec "$FLAKE_LINT" "$@"
