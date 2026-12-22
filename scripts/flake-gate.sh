#!/usr/bin/env bash
#
# The flake gate: every test a change adds or changes runs 20 times, two
# processes at once, shuffled, beside the rest of its target, before it may
# merge. The selection and the run are the `flake-gate` binary of
# crates/ci-tools (src/flake_gate), whose module docs say how both work;
# docs/testing-ci.md, "The flake gate", says how to read a failure.
#
# It runs in CI, on the pull request (the Flake gate check). Outside CI
# (no GITHUB_ACTIONS or CI of `true`) a run that names no test is refused
# (B575am): agents ran the whole selection on their own machines every
# round, on top of CI's, about 51 minutes a time. The one local use:
#
#   ./scripts/flake-gate.sh --test <target> <test> # reproduce a failure CI
#                                                # reported, that test alone,
#                                                # 20 runs (<target>: the
#                                                # integration target, or the
#                                                # package of a unit test)
#   ./scripts/flake-gate.sh --select-only        # print what CI's gate selects
#
# In CI:
#   ./scripts/flake-gate.sh                      # against origin/main
#   ./scripts/flake-gate.sh --base <ref>         # against another base
#   ./scripts/flake-gate.sh --all                # what a change to the whole shared
#                                                # test fixture selects, whatever the diff
#   ./scripts/flake-gate.sh --time-budget        # a pull request's: fit to the budget
#
# FLAKE_GATE_SEED=<n> repeats a failed gate's shuffle order.
set -euo pipefail
command -v cargo > /dev/null || { echo "the flake gate needs cargo" >&2; exit 2; }
# Built once and run directly (scripts/ci-tools-bin.sh); a failed build
# exits 101, as `cargo run` did.
# shellcheck source=scripts/ci-tools-bin.sh
. "$(dirname "$0")/ci-tools-bin.sh"
ci_tools_build || exit 101
exec "$FLAKE_GATE" "$@"
