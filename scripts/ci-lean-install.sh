#!/usr/bin/env bash
#
# Install elan and the Lean toolchain for the Lean job (.github/workflows/lean.yml).
#
#   ./scripts/ci-lean-install.sh elan        # ELAN_VERSION, RUNNER_TEMP and GITHUB_PATH set
#   ./scripts/ci-lean-install.sh toolchain   # what verification/lean-toolchain pins
#
# Each download is tried three times in all, each try bounded. Only a failed
# download is tried again: elan-init.sh and `elan toolchain install` both
# download and install, and exit 1 for either, so what they print decides. A
# failure to install (a directory that cannot be made, a full disk) stops at
# once under its own name. Nothing here runs lake, so no proof is ever retried.
# Tested by scripts/ci-lean-install-test.sh.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=scripts/ci-retry.sh
source "$ROOT/scripts/ci-retry.sh"
LOG=$(mktemp)
trap 'rm -f "$LOG"' EXIT

die() { echo "::error::$1"; exit 1; }

# one_try <what> <seconds> <pattern> <command> [<arg> ...]: one try of a command
# that downloads and installs. Returns its status when the download failed (it
# printed a line matching the pattern, or ran out of time), for retry to try
# again; ends the script when anything else failed.
one_try() {
    local what="$1" limit="$2" pattern="$3" status=0
    shift 3
    timeout "$limit" "$@" >"$LOG" 2>&1 || status=$?
    cat "$LOG" >&2
    [ "$status" -ne 0 ] || return 0
    [ "$status" -ne 124 ] || return "$status"
    # A download that could not be written is a local failure too.
    if grep -qE "$pattern" "$LOG" &&
        ! grep -qE '^curl: \(23\)|unable to write download to disk' "$LOG"; then
        return "$status"
    fi
    die "could not install $what (exit $status); its download did not fail, so it was not tried again"
}

# fetch_and_install <what> <seconds> <pattern> <command> [<arg> ...]
fetch_and_install() {
    retry "download of $1" one_try "$@" || die "could not download $1"
}

case "${1:-}" in
(elan)
    url="https://raw.githubusercontent.com/leanprover/elan/$ELAN_VERSION/elan-init.sh"
    curl -fsSL --retry 2 --retry-all-errors --retry-delay 2 --connect-timeout 30 --max-time 300 \
        "$url" -o "$RUNNER_TEMP/elan-init.sh" || die "could not download the elan installer script, $url"
    # The script fetches the elan binary with a plain curl of its own.
    fetch_and_install "the elan binary (elan-init.sh)" 120 '^elan: command failed: curl ' \
        sh "$RUNNER_TEMP/elan-init.sh" -y --default-toolchain none --no-modify-path
    echo "$HOME/.elan/bin" >>"$GITHUB_PATH"
    ;;
(toolchain)
    # Does nothing when the toolchain is there already.
    toolchain=$(cat "$ROOT/verification/lean-toolchain")
    fetch_and_install "the Lean toolchain $toolchain" 300 '^error: (could not download file|error during download)' \
        elan toolchain install "$toolchain"
    ;;
(*)
    echo "usage: $0 elan|toolchain" >&2
    exit 2
    ;;
esac
