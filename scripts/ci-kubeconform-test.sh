#!/usr/bin/env bash
#
# Tests for scripts/kubeconform.sh, the offline check of the Kubernetes
# manifests, with the real kubeconform and every proxy pointed at a closed
# port, so a download would fail. Run by scripts/ci-infra-check.sh.
#
#   ./scripts/ci-kubeconform-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
FAILS=0
export HTTP_PROXY=http://127.0.0.1:9 HTTPS_PROXY=http://127.0.0.1:9 NO_PROXY=''

# expect <name> <0|1> <text the output holds> <script> <argument...>
expect() {
    local name="$1" want="$2" text="$3" status=0
    shift 3
    "$@" >"$WORK/out" 2>&1 || status=$?
    if [ "$status" = "$want" ] && grep -qF -- "$text" "$WORK/out"; then
        echo "ok   $name"
    else
        echo "FAIL $name: exit $status, want $want and [$text] in:"; cat "$WORK/out"
        FAILS=$((FAILS + 1))
    fi
}

check="$ROOT/scripts/kubeconform.sh"
job="$ROOT/deploy/kubernetes/migrate-job.yaml"
expect "a valid manifest passes with no network" 0 "Valid: 1, Invalid: 0, Errors: 0, Skipped: 0" "$check" "$job"

awk '{ print } /^spec:/ { print "  notAField: true" }' "$job" >"$WORK/unknown-field.yaml"
expect "an unknown field fails" 1 "Valid: 0, Invalid: 1, Errors: 0, Skipped: 0" "$check" "$WORK/unknown-field.yaml"

printf 'apiVersion: example.org/v1\nkind: Gadget\nmetadata:\n  name: x\n' >"$WORK/gadget.yaml"
expect "a kind with no local schema fails" 1 "Valid: 0, Invalid: 0, Errors: 1, Skipped: 0" "$check" "$WORK/gadget.yaml"
# Only the version CI uses says the whole file name (scripts/kubeconform.sh).
missing=gadget-
[ "$("${KUBECONFORM:-kubeconform}" -v)" != v0.6.7 ] || missing=gadget-example-v1.json
expect "and the missing schema is named, with how to add it" 1 \
    "./scripts/refresh-kubernetes-schemas.sh $missing" "$check" "$WORK/gadget.yaml"

mkdir -p "$WORK/copy/scripts" "$WORK/copy/deploy"
cp "$check" "$WORK/copy/scripts/"
cp -R "$ROOT/deploy/kubernetes-schemas" "$WORK/copy/deploy/"
echo '{}' >"$WORK/copy/deploy/kubernetes-schemas/master-standalone-strict/job-batch-v1.json"
expect "a schema edited by hand fails" 1 "does not match its SHA256SUMS" "$WORK/copy/scripts/kubeconform.sh" "$job"

[ "$FAILS" -eq 0 ] || { echo "$FAILS kubeconform check(s) failed"; exit 1; }
echo "all kubeconform checks passed"
