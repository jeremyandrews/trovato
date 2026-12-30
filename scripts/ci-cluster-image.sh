#!/usr/bin/env bash
#
# Assembles the image the Cluster job tests on an ordinary pull request
# (B575by), compiling nothing: the release `Dockerfile`'s own runtime stage,
# with its `builder` stage replaced by a directory holding the kernel and the
# plugins this CI run built, and its `runtime-base` stage by a base whose C
# library is no older than the runner's, which the kernel was linked on. There
# is no second description of the image, so its layout, plugins, assets, health
# check and command cannot differ from the release's.
#
#   ci-cluster-image.sh <a11y-kernel.tar.zst> <image-plugins.tar> <tag>
#
# RUNTIME_BASE is the base image, pinned by digest, and BASE_REGISTRY what the
# Dockerfile's own argument of that name is. Refuses a kernel built from
# another commit than the checkout's (tests/theme-a11y/scripts/unpack-kernel.sh)
# and an archive without exactly the plugins the Dockerfile builds. DOCKER names the
# docker command (the scripts test feeds it a stub).
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: $0 <a11y-kernel.tar.zst> <image-plugins.tar> <tag>" >&2
  exit 2
fi
KERNEL=$1 PLUGINS=$2 TAG=$3
DOCKER=${DOCKER:-docker}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
RUNTIME_BASE=${RUNTIME_BASE:?RUNTIME_BASE must name the base image}
cd "$ROOT"

for f in "$KERNEL" "$PLUGINS"; do
  [ -s "$f" ] || { echo "::error::$f is missing or empty: this run's build did not hand it over; re-run all jobs"; exit 1; }
done
case "$RUNTIME_BASE" in
  (*@sha256:*) ;;
  (*) echo "::error::RUNTIME_BASE is not pinned by digest: $RUNTIME_BASE"; exit 1 ;;
esac
# A renamed stage would make the replacement below replace nothing, and the
# build compile the kernel after all.
for stage in builder runtime-base; do
  grep -qE "^FROM .* AS $stage\$" Dockerfile || { echo "::error::the Dockerfile has no stage named $stage for this script to replace"; exit 1; }
done

ctx=$(mktemp -d)
trap 'rm -rf "$ctx"' EXIT
src="$ctx/usr/src/trovato"
wasm="$src/target/wasm32-wasip1/release"
mkdir -p "$src/target/release" "$wasm"

tests/theme-a11y/scripts/unpack-kernel.sh "$KERNEL"
cp target/debug/trovato "$src/target/release/trovato"

tar -C "$wasm" -xf "$PLUGINS"
# The same names both ways: one missing is a plugin the image lacks, one more
# is a plugin the release does not carry.
./scripts/ci-image-plugins.sh --list | sed 's/$/.wasm/' | sort > "$ctx/want"
find "$wasm" -mindepth 1 | sed "s|^$wasm/||" | sort > "$ctx/have"
if ! diff "$ctx/want" "$ctx/have"; then
  echo "::error::the plugins handed over are not the ones the Dockerfile builds (above: < the Dockerfile's, > this run's)"
  exit 1
fi
rm "$ctx/want" "$ctx/have"
# What the release build copies from its checkout: the committed files.
git archive HEAD plugins | tar -C "$src" -xf -

"$DOCKER" buildx build --load --tag "$TAG" \
  --build-arg "BASE_REGISTRY=${BASE_REGISTRY:?BASE_REGISTRY must be set}" \
  --build-context "builder=$ctx" \
  --build-context "runtime-base=docker-image://$RUNTIME_BASE" \
  .

# Said here, not found out as a server that never answers: the runner moved to
# a newer system than the base, and the base has to follow.
if ! "$DOCKER" run --rm --entrypoint ./trovato "$TAG" --version; then
  echo "::error::the kernel this run built does not start in $RUNTIME_BASE. If its C library is older than the runner's (above: GLIBC), move the base to the runner's release (docs/testing-ci.md, \"The Cluster job's image\")"
  exit 1
fi
