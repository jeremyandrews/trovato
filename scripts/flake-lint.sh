#!/usr/bin/env bash
#
# The flake lint: a test that skips when a service is missing with no switch
# that makes CI fail instead, and a fixed path under the system temporary
# directory. scripts/flake_lint.py has the rules; the allowed lines are in
# scripts/flake-lint-allowlist.txt.
set -euo pipefail
command -v python3 > /dev/null || { echo "the flake lint needs python3" >&2; exit 2; }
exec python3 "$(cd "$(dirname "$0")" && pwd)/flake_lint.py" "$@"
