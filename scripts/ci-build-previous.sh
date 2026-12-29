#!/usr/bin/env bash
#
# The previous release's kernel for ci.yml's Rollback job: built in the source
# tree <tree> into <out>/trovato, with the commit it was built from beside it.
#
#   ci-build-previous.sh <tree> <out>
#
# Does nothing when <out> already holds the kernel of <tree>'s commit, restored
# from the cache. The cache's key holds this file's hash, so a change to how
# the kernel is built is a new entry (ci.yml says what else is in the key).
#
# Debug symbols are stripped: nothing the rollback test reads is in them, and
# they are most of the file. The symbol table stays, so a panic's backtrace
# still names its functions.
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $0 <tree> <out>" >&2
  exit 2
fi
tree=$1 out=$2
commit=$(git -C "$tree" rev-parse HEAD)
if [ -x "$out/trovato" ] && [ "$(cat "$out/commit" 2> /dev/null)" = "$commit" ]; then
  echo "the previous kernel ($commit) is cached: $(du -h "$out/trovato" | cut -f1)"
  exit 0
fi
# A target directory of its own: target/ is where the prebuilt tests go.
target="$out.target"
(cd "$tree" && CARGO_TARGET_DIR="$target" cargo build -p trovato-kernel --bin trovato)
rm -rf "$out"
mkdir -p "$out"
cp "$target/debug/trovato" "$out/trovato"
before=$(du -h "$out/trovato" | cut -f1)
strip --strip-debug "$out/trovato"
echo "$commit" > "$out/commit"
rm -rf "$target"
echo "built the previous kernel ($commit): $(du -h "$out/trovato" | cut -f1), $before before its debug symbols were stripped"
