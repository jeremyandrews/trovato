#!/usr/bin/env bash
# Unpack the kernel the Accessibility kernel job built (ci.yml, `a11y-kernel`)
# into target/debug, for a part of the Theme or the Admin accessibility
# checks, and refuse one built from another commit than this checkout's.
#
#   tests/theme-a11y/scripts/unpack-kernel.sh <a11y-kernel.tar.zst>
set -euo pipefail

mkdir -p target/debug
zstd -d -q -c "$1" | tar -C target/debug -xf -
rm "$1"
built=$(cat target/debug/trovato.commit)
here=$(git rev-parse HEAD)
if [ ! -x target/debug/trovato ] || [ "$built" != "$here" ]; then
    echo "::error::the kernel to check is missing or was built from $built, not $here: re-run all jobs"
    exit 1
fi
