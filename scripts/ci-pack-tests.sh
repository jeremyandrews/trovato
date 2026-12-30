#!/usr/bin/env bash
# Packs what Build tests built for the Test shards into one zstd tarball: the
# PREBUILD manifest (scripts/ci-test-shard.sh), the binaries it names and the
# plugins the tests load. Everything else a test reads (sources, templates,
# migrations, fixtures) is in the shard's own checkout, at the same path.
#
#   ci-pack-tests.sh MANIFEST OUT.tar.zst
#
# Run from the checkout, which every path in MANIFEST is under. One file, so
# the executables keep their mode (an artifact does not) and a job unpacks it
# with one command, which needs the same window as here:
#
#   zstd -d --long=31 -q -c OUT.tar.zst | tar -xf -
#
# Every shard waits for the upload, so the size is what counts, in two steps
# (docs/testing-ci.md, "The hand over", has the measurements):
#
# - The symbol tables stay behind. The line tables name every function, file
#   and line a backtrace prints, and the symbol table names the functions
#   again. Only the packed copies lose it: the build's own files are Cargo's.
# - A 2 GB window (--long=31): each bundle holds its own copy of the kernel,
#   and with zstd's usual window of a few MB no copy is ever seen as one.
set -euo pipefail

manifest=${1:?usage: ci-pack-tests.sh MANIFEST OUT.tar.zst}
out=${2:?usage: ci-pack-tests.sh MANIFEST OUT.tar.zst}
here=$PWD
work=$(mktemp -d "${TMPDIR:-/tmp}/pack-tests.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT

awk '$1 == "bundle" || $1 == "bin" { print $2 } $1 == "test" { print $4 }' "$manifest" > "$work/absolute"
[ -s "$work/absolute" ] || { echo "::error::$manifest names no executable"; exit 1; }
while read -r exe; do
  case "$exe" in
    ("$here"/*) ;;
    (*) echo "::error::$manifest names $exe, outside the checkout $here"; exit 1 ;;
  esac
  [ -x "$exe" ] || { echo "::error::$manifest names $exe, which is not there"; exit 1; }
  echo "${exe#"$here"/}"
done < "$work/absolute" > "$work/binaries"

# Everything is laid out in one directory first, which any tar can pack.
{
  echo "${manifest#"$here"/}"
  ls plugins/*/*.wasm plugins/ritrovo_importer/BUILT_FROM
} > "$work/files"
mkdir "$work/packed"
sed 's|/[^/]*$||' "$work/files" "$work/binaries" | sort -u | while read -r dir; do mkdir -p "$work/packed/$dir"; done
while read -r f; do cp "$f" "$work/packed/$f"; done < "$work/files"
# Side by side: a bundle is about 900 MB.
xargs -P 4 -I '{}' "${OBJCOPY:-objcopy}" --strip-all --wildcard '--keep-section=.debug_*' '{}' "$work/packed/{}" < "$work/binaries"

cat "$work/files" "$work/binaries" > "$work/all"
tar -C "$work/packed" -cf - -T "$work/all" | zstd -T0 -6 --long=31 -q -f -o "$out"
echo "packed $(wc -l < "$work/all" | tr -d ' ') files: $(du -sh "$out" | cut -f1) compressed, $(du -sh "$work/packed" | cut -f1) before"
