#!/usr/bin/env bash
# Run trovato commands on a site in a pod of their own, never in a server
# (README, Running a command on a site). A command is a second kernel: run
# with `kubectl exec` in a server's container it takes its memory from that
# server's limit, and a server that has worked for a while has too little
# left. The work pod is made from the live Deployment's own pod (lib.sh,
# offline_pod): the servers' image, settings, Secret, volumes and security
# settings, nothing they lack, no probe, and memory of its own. It is labelled
# app.kubernetes.io/component=work, so no request is sent to it and nothing
# that counts the servers counts it. Kubernetes ends it after its deadline
# even if nobody removes it.
#
#   deploy/aws/scripts/work-pod.sh <site> run <arguments>
#       One `trovato <arguments>` in a new pod: standard input reaches the
#       command (a password goes there, never in the arguments), its output is
#       shown, and the script exits with its status. The pod is removed on
#       every way out, Ctrl-C included.
#   deploy/aws/scripts/work-pod.sh <site> start
#       A pod that waits. Prints the prefix that runs a program in it,
#       `kubectl --context <context> -n <site> exec -i pod/<name> --`, for a
#       script that runs many commands or stages files in its /tmp.
#   deploy/aws/scripts/work-pod.sh <site> stop <name>
#       Removes that pod. Refuses any pod that is not a work pod.
#
# WORK_POD_SECONDS is the deadline (default 14400, four hours). The arguments
# reach the Kubernetes API as a command line: never put a secret in them.
# Needs kubectl, jq and a site that add-site.sh has deployed.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need kubectl jq

usage="usage: $0 <site> run <arguments> | $0 <site> start | $0 <site> stop <name>"
site="${1:-}"
mode="${2:-}"
[[ -n "$site" && -n "$mode" ]] || die "$usage"
shift 2
check_site "$site"
deadline="${WORK_POD_SECONDS:-14400}"
if ! [[ "$deadline" =~ ^[0-9]+$ ]] || ((deadline < 60 || deadline > 86400)); then
    die "WORK_POD_SECONDS must be between 60 and 86400"
fi
# What `start` prints and every work pod's name looks like: nothing in it but
# the time it was made and four random digits.
NAME_PATTERN='^trovato-work-[0-9]{14}-[0-9a-f]{4}$'

# Ask Kubernetes to remove a work pod; never waits, never fails the caller.
remove() {
    kubectl -n "$site" delete pod "$1" --ignore-not-found --wait=false >/dev/null 2>&1 ||
        echo "work-pod.sh: could not remove pod $1 in $site; its deadline ends it (work-pod.sh $site stop $1)" >&2
}

# Make a work pod named $1 and wait until it can run a command.
make_pod() {
    local name="$1" deployment
    deployment="$(kubectl -n "$site" get deployment trovato -o json)" || die "could not read $site's Deployment (add-site.sh first)"
    offline_pod work <<<"$deployment" | jq --arg name "$name" --arg ns "$site" --argjson deadline "$deadline" '{
        apiVersion: "v1", kind: "Pod",
        metadata: {name: $name, namespace: $ns, labels: .metadata.labels,
            # Not moved to another node half way through a load.
            annotations: {"karpenter.sh/do-not-disrupt": "true"}},
        spec: (.spec + {activeDeadlineSeconds: $deadline, terminationGracePeriodSeconds: 10}
            | .containers[0].command = ["sleep", ($deadline | tostring)])}' |
        kubectl create -f - >/dev/null || return 1
    # A new node may be started for it and the image pulled: minutes, not seconds.
    if ! kubectl -n "$site" wait --for=condition=Ready "pod/$name" --timeout=600s >/dev/null; then
        kubectl -n "$site" get pod "$name" -o wide >&2 || true
        return 1
    fi
}

new_name() {
    printf 'trovato-work-%s-%04x' "$(date -u +%Y%m%d%H%M%S)" "$((RANDOM % 65536))"
}

case "$mode" in
run)
    [[ $# -gt 0 ]] || die "$usage"
    name="$(new_name)"
    # Removed however this ends: lib.sh turns Ctrl-C and a kill into an exit.
    trap 'rm -rf "$PRIVATE_DIR"; remove "$name"' EXIT
    make_pod "$name" || die "the work pod for $site did not start"
    status=0
    kubectl -n "$site" exec -i "pod/$name" -- ./trovato "$@" || status=$?
    exit "$status"
    ;;
start)
    [[ $# -eq 0 ]] || die "$usage"
    name="$(new_name)"
    started=""
    trap 'rm -rf "$PRIVATE_DIR"; [[ -n "$started" ]] || remove "$name"' EXIT
    make_pod "$name" || die "the work pod for $site did not start"
    started=yes
    echo "work-pod.sh: pod $name is ready; remove it with: $0 $site stop $name" >&2
    echo "kubectl --context $KUBE_CONTEXT -n $site exec -i pod/$name --"
    ;;
stop)
    [[ $# -eq 1 ]] || die "$usage"
    name="$1"
    [[ "$name" =~ $NAME_PATTERN ]] || die "'$name' is not a work pod's name: only a pod work-pod.sh made is removed"
    if ! out="$(kubectl -n "$site" get pod "$name" -o json 2>&1)"; then
        [[ "$out" == *NotFound* ]] || die "could not ask the cluster about pod $name: $out"
        echo "work-pod.sh: no pod $name in $site" >&2
        exit 0
    fi
    [[ "$(jq -r '.metadata.labels | "\(.["app.kubernetes.io/name"]) \(.["app.kubernetes.io/component"])"' <<<"$out")" == "trovato work" ]] ||
        die "pod $name in $site is not a work pod: it is not removed"
    kubectl -n "$site" delete pod "$name" --ignore-not-found --wait=false >/dev/null
    echo "work-pod.sh: pod $name is removed" >&2
    ;;
*) die "$usage" ;;
esac
