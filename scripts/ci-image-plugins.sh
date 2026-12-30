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

# The `-p <name>` words of the RUN that builds for wasm32-wasip1, its
# continuation lines joined. Only that one spelling is read, and a build
# written any other way (`--package`, `-pname`, `--workspace`, a second
# command) fails here: a word passed over would be a plugin the release image
# has and the test image lacks, with nothing to say so.
if ! list=$(awk '
  /^[[:space:]]*#/ { next }
  /\\$/ { buf = buf substr($0, 1, length($0) - 1) " "; next }
  { line = buf $0; buf = "" }
  line ~ /cargo/ && line ~ /build/ && line ~ /wasm32-wasip1/ {
    n = split(line, w, /[[:space:]]+/)
    if (w[1] != "RUN" || w[2] != "cargo" || w[3] != "build") { print w[1] " " w[2] " " w[3] > "/dev/stderr"; exit 1 }
    for (i = 4; i <= n; i++) {
      if (w[i] == "" || w[i] == "--release" || w[i] == "--locked") continue
      if (w[i] == "--target" && w[i + 1] == "wasm32-wasip1") { i++; continue }
      if (w[i] == "-p" && w[i + 1] ~ /^[a-z][a-z0-9_]*$/) { print w[++i]; continue }
      print w[i] > "/dev/stderr"; exit 1
    }
  }' "$DOCKERFILE"); then
  echo "::error::$DOCKERFILE builds the plugins with words this script does not read (above); write each as \`-p <plugin>\`, or teach it" >&2
  exit 1
fi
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
