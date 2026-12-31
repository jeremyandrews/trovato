#!/usr/bin/env bash
#
# Kubernetes manifests against the schemas in deploy/kubernetes-schemas/, in
# strict mode and with no network: the one way CI runs kubeconform (the
# Kubernetes manifests job in ci.yml, and scripts/ci-infra-check.sh). Takes
# kubeconform's own arguments; KUBECONFORM names the binary. Needs jq.
#
#   ./scripts/kubeconform.sh deploy/kubernetes/
#
# A manifest of a kind with no schema here fails, and the missing file is
# named with the command that adds it (docs/testing-ci.md, "Kubernetes
# schemas").
set -euo pipefail
# SHA256SUMS is in C order; in another locale the glob below could list the
# files in another order.
export LC_ALL=C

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

# The path is kubeconform's own upstream layout. The function has a name of
# its own, and `command` runs the program even when KUBECONFORM is the bare
# name: a function named kubeconform that ran kubeconform called itself until
# the shell ran out of memory (B575bg).
run_kubeconform() {
    command "${KUBECONFORM:-kubeconform}" -strict \
        -schema-location "$DIR/{{.NormalizedKubernetesVersion}}-standalone{{.StrictSuffix}}/{{.ResourceKind}}{{.KindSuffix}}.json" "$@"
}
status=0
run_kubeconform -summary "$@" | tee "$WORK/out" || status=$?
# The text output names only the kind. The JSON output has the apiVersion too,
# and the file is named after both: Service v1 is service-v1.json, Role
# rbac.authorization.k8s.io/v1 is role-rbac-v1.json. This second run only
# words the message; the result is the first run's.
if [ "$status" -ne 0 ] && grep -q 'could not find schema for' "$WORK/out"; then
    { run_kubeconform -output json "$@" || true; } | jq -r '
        .resources[] | select(.msg | startswith("could not find schema for"))
        | (.version | split("/")) as $v
        | ([.kind, ($v[0] | split(".")[0])] + $v[1:]) | join("-") | ascii_downcase + ".json"' |
        sort -u | while IFS= read -r name; do
        echo "no schema $name in deploy/kubernetes-schemas/; if the manifest's kind and apiVersion are right, add it with: ./scripts/refresh-kubernetes-schemas.sh $name" >&2
    done
fi
exit "$status"
