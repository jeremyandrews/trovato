#!/usr/bin/env bash
#
# The flake lint: a test that skips when a service is missing with no switch
# that makes CI fail instead, and a fixed path under the system temporary
# directory. The `flake-lint` binary of crates/ci-tools (src/flake_lint.rs)
# has the rules; the allowed lines are in scripts/flake-lint-allowlist.txt.
set -euo pipefail
command -v cargo > /dev/null || { echo "the flake lint needs cargo" >&2; exit 2; }
exec cargo run --locked --quiet --manifest-path "$(cd "$(dirname "$0")/.." && pwd)/Cargo.toml" \
    -p trovato-ci-tools --bin flake-lint -- "$@"
