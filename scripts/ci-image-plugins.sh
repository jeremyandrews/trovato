#!/usr/bin/env bash
#
# The WASM plugins the release image carries, built for the Cluster job's test
# image (B575by). The one list of them is the `Dockerfile`'s own build command,
# read here, so the two images cannot carry different plugins.
#
#   ./scripts/ci-image-plugins.sh --list      print the list, one per line
#   ./scripts/ci-image-plugins.sh <out.tar>   build them and pack the modules
#
# Build tests runs it after scripts/ci-build-plugins.sh and the upload its
# shards wait for: most of the list is built by then, so this compiles only what
# that script's list leaves out. The archive holds <name>.wasm files and
# nothing else.
#
# DOCKERFILE names another Dockerfile (the scripts test feeds it made-up ones).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DOCKERFILE=${DOCKERFILE:-$ROOT/Dockerfile}

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
  echo "usage: $0 --list | <out.tar>" >&2
  exit 2
fi

# The `-p <name>` words of the one RUN that builds for wasm32-wasip1, its
# continuation lines joined.
list=$(awk '
  /^[[:space:]]*#/ { next }
  /\\$/ { buf = buf substr($0, 1, length($0) - 1) " "; next }
  { line = buf $0; buf = "" }
  line ~ /^RUN cargo build / && line ~ /--target wasm32-wasip1/ {
    n = split(line, w, /[[:space:]]+/)
    for (i = 1; i < n; i++) if (w[i] == "-p") print w[i + 1]
  }' "$DOCKERFILE")
if [ -z "$list" ]; then
  echo "::error::$DOCKERFILE has no \`RUN cargo build --target wasm32-wasip1 ... -p <plugin>\`, which this script reads the image's plugins from" >&2
  exit 1
fi
if [ "$1" = --list ]; then
  printf '%s\n' "$list"
  exit 0
fi

out=$1
cd "$ROOT"
args=()
files=()
while read -r name; do
  args+=(-p "$name")
  files+=("$name.wasm")
done <<< "$list"
cargo build --locked "${args[@]}" --target wasm32-wasip1 --release
tar -C "${CARGO_TARGET_DIR:-target}/wasm32-wasip1/release" -cf "$out" "${files[@]}"
echo "packed the image's ${#files[@]} plugins into $out"
