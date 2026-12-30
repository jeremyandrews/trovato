#!/usr/bin/env bash
# Unpacks Build tests' `prebuilt-tests` artifact in the checkout, for the jobs
# that run its tests (.github/workflows/ci.yml: the Test shards and Rollback;
# flake-gate.yml), and removes the tarball.
#
#   ci-unpack-prebuilt.sh prebuilt-tests.tar.zst
#
# Build tests packs with a window of 2 GB (`--long=31`), and zstd refuses to
# unpack that unless it is told to allow the same. Here so no job can forget:
# ci-scripts-test.sh fails a workflow that downloads the artifact and does not
# unpack it with this script (docs/testing-ci.md, "The hand over").
set -euo pipefail

tarball=${1:?usage: ci-unpack-prebuilt.sh prebuilt-tests.tar.zst}
zstd -d --long=31 -q -c "$tarball" | tar -xf -
rm "$tarball"
# CARGO_TARGET_TMPDIR, which cargo makes when it builds.
mkdir -p target/tmp
