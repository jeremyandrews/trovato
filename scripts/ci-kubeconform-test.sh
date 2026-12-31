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

# bounded <seconds> <command...>: the command in a process group of its own,
# with 2 GB of memory where the system allows a limit, and the whole group
# killed past the time, with exit 124. macOS has no timeout(1) and ships bash
# 3.2; a function that calls itself recurses in a subshell of the pipeline, so
# killing only the script would leave it running.
bounded() {
    local limit="$1" pid n=0 status=0
    shift
    set -m
    (ulimit -v 2000000 2>/dev/null || true; exec "$@") </dev/null &
    pid=$!
    set +m
    while kill -0 "$pid" 2>/dev/null; do
        if [ "$n" -ge $((limit * 10)) ]; then
            kill -KILL -- "-$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
            echo "still running after ${limit}s: killed"
            return 124
        fi
        sleep 0.1
        n=$((n + 1))
    done
    wait "$pid" || status=$?
    return "$status"
}

check="$ROOT/scripts/kubeconform.sh"
job="$ROOT/deploy/kubernetes/migrate-job.yaml"

# With KUBECONFORM unset, or the bare name, the script runs the kubeconform on
# PATH and not itself (B575bg). A stand in that prints its arguments, so CI,
# which has the real one only at the path in KUBECONFORM, runs this too.
mkdir "$WORK/fake"
cat >"$WORK/fake/kubeconform" <<'SH'
#!/usr/bin/env bash
echo "the kubeconform on PATH ran with: $*"
echo "Summary: 1 resource found in 1 file - Valid: 1, Invalid: 0, Errors: 0, Skipped: 0"
SH
chmod +x "$WORK/fake/kubeconform"
# Every argument, in order: the fixed ones and then the caller's.
ran="the kubeconform on PATH ran with: -strict -schema-location $ROOT/deploy/kubernetes-schemas/{{.NormalizedKubernetesVersion}}-standalone{{.StrictSuffix}}/{{.ResourceKind}}{{.KindSuffix}}.json -summary $job"
# The script's own temporary directory goes under WORK, so a run the watchdog
# kills, whose EXIT trap never runs, leaves nothing behind.
mkdir "$WORK/tmp"
expect "with KUBECONFORM unset, the kubeconform on PATH runs with the arguments given" 0 "$ran" \
    bounded 10 env -u KUBECONFORM TMPDIR="$WORK/tmp" PATH="$WORK/fake:$PATH" "$check" "$job"
expect "with KUBECONFORM=kubeconform, the kubeconform on PATH runs with the arguments given" 0 "$ran" \
    bounded 10 env KUBECONFORM=kubeconform TMPDIR="$WORK/tmp" PATH="$WORK/fake:$PATH" "$check" "$job"
# The checks below run the script unbounded, with the caller's KUBECONFORM:
# if the script calls itself, stop here rather than loop in them.
[ "$FAILS" -eq 0 ] || { echo "$FAILS kubeconform check(s) failed; the checks after them were not run"; exit 1; }

expect "a valid manifest passes with no network" 0 "Valid: 1, Invalid: 0, Errors: 0, Skipped: 0" "$check" "$job"

awk '{ print } /^spec:/ { print "  notAField: true" }' "$job" >"$WORK/unknown-field.yaml"
expect "an unknown field fails" 1 "Valid: 0, Invalid: 1, Errors: 0, Skipped: 0" "$check" "$WORK/unknown-field.yaml"

printf 'apiVersion: example.org/v1\nkind: Gadget\nmetadata:\n  name: x\n' >"$WORK/gadget.yaml"
expect "a kind with no local schema fails" 1 "Valid: 0, Invalid: 0, Errors: 1, Skipped: 0" "$check" "$WORK/gadget.yaml"
expect "and the missing schema is named, with how to add it" 1 \
    "./scripts/refresh-kubernetes-schemas.sh gadget-example-v1.json" "$check" "$WORK/gadget.yaml"
printf 'apiVersion: v1\nkind: Gizmo\nmetadata:\n  name: x\n' >"$WORK/gizmo.yaml"
expect "a core kind's missing schema is named without a group" 1 \
    "./scripts/refresh-kubernetes-schemas.sh gizmo-v1.json" "$check" "$WORK/gizmo.yaml"

# A locale whose sort ignores punctuation puts ingressclass- before ingress-.
expect "the locale does not change the checksum comparison" 0 "Valid: 1," env LC_ALL=en_US.UTF-8 "$check" "$job"

mkdir -p "$WORK/copy/scripts" "$WORK/copy/deploy"
cp "$check" "$ROOT/scripts/refresh-kubernetes-schemas.sh" "$WORK/copy/scripts/"
cp -R "$ROOT/deploy/kubernetes-schemas" "$WORK/copy/deploy/"
echo '{}' >"$WORK/copy/deploy/kubernetes-schemas/master-standalone-strict/job-batch-v1.json"
expect "a schema edited by hand fails" 1 "does not match its SHA256SUMS" "$WORK/copy/scripts/kubeconform.sh" "$job"

# The repair that message names, for a deleted schema, with a curl that serves
# the files of the checkout in place of the upstream.
mkdir "$WORK/bin"
cat >"$WORK/bin/curl" <<'SH'
#!/usr/bin/env bash
while [ $# -gt 1 ]; do case "$1" in (-o) out="$2"; shift 2 ;; (*) shift ;; esac; done
cp "$FAKE_UPSTREAM/${1#*/kubernetes-json-schema/*/}" "$out"
SH
chmod +x "$WORK/bin/curl"
rm "$WORK/copy/deploy/kubernetes-schemas/master-standalone-strict/job-batch-v1.json"
expect "a deleted schema fails" 1 "does not match its SHA256SUMS" "$WORK/copy/scripts/kubeconform.sh" "$job"
expect "the refresh script fetches it again" 0 "fetching master-standalone-strict/job-batch-v1.json" \
    env PATH="$WORK/bin:$PATH" FAKE_UPSTREAM="$ROOT/deploy/kubernetes-schemas" "$WORK/copy/scripts/refresh-kubernetes-schemas.sh"
expect "and the manifest then passes" 0 "Valid: 1," "$WORK/copy/scripts/kubeconform.sh" "$job"

[ "$FAILS" -eq 0 ] || { echo "$FAILS kubeconform check(s) failed"; exit 1; }
echo "all kubeconform checks passed"
