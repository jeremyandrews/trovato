#!/usr/bin/env bash
#
# Kubernetes manifests against the schemas in deploy/kubernetes-schemas/, in
# strict mode and with no network: the one way CI runs kubeconform (the
# Kubernetes manifests job in ci.yml, and scripts/ci-infra-check.sh). Takes
# kubeconform's own arguments; KUBECONFORM names the binary.
#
#   ./scripts/kubeconform.sh deploy/kubernetes/
#
# A manifest of a kind with no schema here fails, and the missing file is
# named with the command that adds it (docs/testing-ci.md, "Kubernetes
# schemas").
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DIR="$ROOT/deploy/kubernetes-schemas"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# The copy is the upstream's, unchanged: a schema edited by hand could pass
# anything, and one missing from the list came from nowhere.
if ! (cd "$DIR" && shasum -a 256 LICENSE master-standalone-strict/*.json) | diff "$DIR/SHA256SUMS" - >&2; then
    echo "deploy/kubernetes-schemas/ does not match its SHA256SUMS (above): run ./scripts/refresh-kubernetes-schemas.sh" >&2
    exit 1
fi

# The path is kubeconform's own upstream layout. -debug makes the version CI
# uses (0.6.7) say on stderr which file it looked for; the line per schema
# found is left out. A later version names only the kind.
status=0
"${KUBECONFORM:-kubeconform}" -strict -summary -debug \
    -schema-location "$DIR/{{.NormalizedKubernetesVersion}}-standalone{{.StrictSuffix}}/{{.ResourceKind}}{{.KindSuffix}}.json" \
    "$@" 2>"$WORK/err" | tee "$WORK/out" || status=$?
grep -v 'using schema found at ' "$WORK/err" >&2 || true
if [ "$status" -ne 0 ]; then
    missing=$(sed -n 's|.*could not open file .*/\([^/ ]*\.json\).*|\1|p' "$WORK/err" | LC_ALL=C sort -u)
    if [ -z "$missing" ]; then
        missing=$(sed -n 's|.*could not find schema for \([A-Za-z0-9]*\).*|\1|p' "$WORK/out" |
            tr '[:upper:]' '[:lower:]' | sed 's|$|-<first part of the API group>-<version>.json|' | LC_ALL=C sort -u)
    fi
    [ -z "$missing" ] || while IFS= read -r name; do
        echo "no schema $name in deploy/kubernetes-schemas/; if the manifest's kind and apiVersion are right, add it with: ./scripts/refresh-kubernetes-schemas.sh $name" >&2
    done <<<"$missing"
fi
exit "$status"
