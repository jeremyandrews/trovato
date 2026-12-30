#!/usr/bin/env bash
# Packs a prebuilt manifest and the test executables it names into one zstd
# tarball, for a CI job that builds test binaries to hand them to the Flake
# gate (.github/workflows/ci.yml: Unit tests, Build tests, Pagefind Harness).
#
#   ci-pack-prebuilt.sh MANIFEST OUT.tar.zst [FILE...]
#
# Each FILE, a path under the working directory, is packed too: what another
# reader of the tarball needs beside the executables (the Cluster job).
#
# MANIFEST holds `unit <pkg> <exe>` and `test <pkg> <target> <exe> <dir>`
# lines (`flake-gate --manifest-from`, from cargo's own messages), every path
# absolute and under the working directory, the checkout: the gate's runner
# checks out at the same path, so it unpacks them where they were built. One
# tarball, so the executables keep their mode (an artifact does not); the
# Flake gate unpacks it with one command, as a shard unpacks Build tests'.
# Fails on an executable outside the checkout or missing, and on a manifest
# that names none.
set -euo pipefail

manifest=${1:?usage: ci-pack-prebuilt.sh MANIFEST OUT.tar.zst}
out=${2:?usage: ci-pack-prebuilt.sh MANIFEST OUT.tar.zst}
here=$PWD
list=$(mktemp)
trap 'rm -f "$list"' EXIT

echo "${manifest#"$here"/}" > "$list"
n=0
while read -r kind _ f3 f4 _; do
  case "$kind" in
    (unit) exe=$f3 ;;
    (test) exe=$f4 ;;
    (*) continue ;;
  esac
  case "$exe" in
    ("$here"/*) ;;
    (*) echo "::error::$manifest names $exe, outside the checkout $here"; exit 1 ;;
  esac
  [ -f "$exe" ] || { echo "::error::$manifest names $exe, which is not there"; exit 1; }
  echo "${exe#"$here"/}" >> "$list"
  n=$((n + 1))
done < "$manifest"
[ "$n" -gt 0 ] || { echo "::error::$manifest names no executable"; exit 1; }
shift 2
for f in "$@"; do
  [ -s "$f" ] || { echo "::error::$f, to be packed too, is missing or empty"; exit 1; }
  echo "${f#"$here"/}" >> "$list"
done

tar -cf - -T "$list" | zstd -T0 -3 -q -f -o "$out"
echo "packed $n executable(s) of $manifest: $(du -sh "$out" | cut -f1) compressed"
