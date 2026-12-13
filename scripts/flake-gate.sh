#!/usr/bin/env bash
#
# The flake gate: every test a change adds or changes runs 20 times, two
# processes at once, shuffled, beside the rest of its target, before it may
# merge. The selection and the run are in scripts/flake_gate.py, which says
# how both work; docs/testing-ci.md, "The flake gate", says how to read a
# failure.
#
#   ./scripts/flake-gate.sh                      # against origin/main
#   ./scripts/flake-gate.sh --base <ref>         # against another base
#   ./scripts/flake-gate.sh --select-only        # print the selection only
#
# FLAKE_GATE_SEED=<n> repeats a failed gate's shuffle order.
set -euo pipefail
command -v python3 > /dev/null || { echo "the flake gate needs python3" >&2; exit 2; }
exec python3 "$(cd "$(dirname "$0")" && pwd)/flake_gate.py" "$@"
