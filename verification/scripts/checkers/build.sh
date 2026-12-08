#!/usr/bin/env bash
# Build the two upstream tools distributed in Lean and the independent Rust kernel.
set -euo pipefail

output=${1:?expected checker binary directory}
nanoda=${2:?expected pinned nanoda checkout}
lean_sha=611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9
nanoda_sha=7aa17cf6d5aca6a298db935f5a317076db2d1e25
[[ $(lean --githash) == "$lean_sha" && $(git -C "$nanoda" rev-parse HEAD) == "$nanoda_sha" ]]
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
source_dir=$(lean --print-prefix)/src/lean
cp lean-toolchain scripts/checkers/{Replay.lean,lakefile.toml} "$build/"
# Keep the entire upstream implementation. Give its CLI a separate name so
# our single module driver can call replayFromImports in its own process.
sed 's/^unsafe def main (/unsafe def checkerMain (/' "$source_dir/LeanChecker.lean" > "$build/UpstreamChecker.lean"
cp "$source_dir/LeanExport.lean" "$build/ExportCli.lean"
(cd "$build" && lake build)
mkdir -p "$output"
cp "$build"/.lake/build/bin/{exporter,replay} "$output/"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$build/target"}
# Cargo discovers the enclosing Trovato workspace for a nested Actions checkout.
# Build the pinned tree in the standalone scratch directory on both platforms.
mkdir "$build/nanoda"
git -C "$nanoda" archive "$nanoda_sha" | tar -x -C "$build/nanoda"
cargo build --manifest-path "$build/nanoda/Cargo.toml" --locked --release
cp "$CARGO_TARGET_DIR/release/nanoda_bin" "$output/"
