#!/usr/bin/env bash
#
# The flake gate: every test a change adds or changes runs 20 times, two
# processes at once, shuffled, beside the rest of its target, before it may
# merge. The selection and the run are the `flake-gate` binary of
# crates/ci-tools (src/flake_gate), whose module docs say how both work;
# docs/testing-ci.md, "The flake gate", says how to read a failure.
#
#   ./scripts/flake-gate.sh                      # against origin/main
#   ./scripts/flake-gate.sh --base <ref>         # against another base
#   ./scripts/flake-gate.sh --select-only        # print the selection only
#
# FLAKE_GATE_SEED=<n> repeats a failed gate's shuffle order.
set -euo pipefail
command -v cargo > /dev/null || { echo "the flake gate needs cargo" >&2; exit 2; }
exec cargo run --locked --quiet --manifest-path "$(cd "$(dirname "$0")/.." && pwd)/Cargo.toml" \
    -p trovato-ci-tools --bin flake-gate -- "$@"
