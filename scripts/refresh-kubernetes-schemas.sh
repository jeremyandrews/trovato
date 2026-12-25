#!/usr/bin/env bash
#
# Refreshes, or adds to, the Kubernetes schemas scripts/kubeconform.sh checks
# the manifests against (deploy/kubernetes-schemas/; docs/testing-ci.md,
# "Kubernetes schemas"). The only step of those checks that needs the network,
# run by a person and never by CI.
#
#   ./scripts/refresh-kubernetes-schemas.sh job-batch-v1.json   # add a schema
#   ./scripts/refresh-kubernetes-schemas.sh --commit <sha>      # move the pin
#   ./scripts/refresh-kubernetes-schemas.sh                     # fetch all again
#
# Every schema comes from the one commit in deploy/kubernetes-schemas/COMMIT.
# Nothing is written until every download has succeeded. "All" is every file
# in SHA256SUMS or in the directory, so a deleted one comes back; to drop a
# schema, delete the file and its line in SHA256SUMS.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DIR="$ROOT/deploy/kubernetes-schemas"
SET=master-standalone-strict
UPSTREAM=https://raw.githubusercontent.com/yannh/kubernetes-json-schema
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

commit=$(cat "$DIR/COMMIT")
if [ "${1:-}" = --commit ]; then
    commit="${2:-}"
    shift $(( $# < 2 ? $# : 2 ))
fi
if ! [[ "$commit" =~ ^[0-9a-f]{40}$ ]]; then
    echo "a full commit SHA of yannh/kubernetes-json-schema is needed, not [$commit]" >&2; exit 2
fi
for name in "$@"; do
    if ! [[ "$name" =~ ^[a-z0-9.-]+\.json$ ]]; then
        echo "not a schema file name such as job-batch-v1.json: $name" >&2; exit 2
    fi
done

files=(LICENSE)
while IFS= read -r name; do files+=("$SET/$name"); done < <(
    { for f in "$DIR/$SET"/*.json; do [ ! -e "$f" ] || basename "$f"; done
      sed -n "s|.* $SET/||p" "$DIR/SHA256SUMS"
      [ $# -eq 0 ] || printf '%s\n' "$@"; } | LC_ALL=C sort -u)

mkdir -p "$WORK/$SET" "$DIR/$SET"
for f in "${files[@]}"; do
    echo "fetching $f"
    curl -fsSL --retry 2 --retry-all-errors --retry-delay 2 --connect-timeout 30 --max-time 300 \
        -o "$WORK/$f" "$UPSTREAM/$commit/$f" ||
        { echo "could not download $f at $commit; nothing was changed" >&2; exit 1; }
done
for f in "${files[@]}"; do cp "$WORK/$f" "$DIR/$f"; done
echo "$commit" >"$DIR/COMMIT"
(cd "$DIR" && shasum -a 256 "${files[@]}") >"$DIR/SHA256SUMS"
echo "${#files[@]} files from $commit in deploy/kubernetes-schemas/"
