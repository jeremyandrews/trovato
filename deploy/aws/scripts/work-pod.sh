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
# reach the Kubernetes API as a command line: never put a secret in them; the
# forms of the CLI that take a password as an argument are refused.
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
# the time it was made and eight random hexadecimal digits.
NAME_PATTERN='^trovato-work-[0-9]{14}-[0-9a-f]{8}$'

# A password never reaches a command line here (see above). The forms of the
# CLI that take one as an argument are refused before anything runs: a
# password after the user name of `user reset-password` (it reads one from
# standard input when there is none), and `--admin-password`, which
# `generate` has no other way to take: it is not run on AWS.
refuse_secret_arguments() {
    local arg positional=0 after_site="" i
    for arg in "$@"; do
        [[ "$arg" != --admin-password && "$arg" != --admin-password=* ]] ||
            die "a password is never an argument here: --admin-password is refused (generate is not run on AWS)"
    done
    for ((i = 1; i < $#; i++)); do
        if [[ "${!i}" == user ]]; then
            local j=$((i + 1))
            [[ "${!j}" == reset-password ]] || return 0
            for arg in "${@:j+1}"; do
                if [[ -n "$after_site" ]]; then after_site=""; continue; fi
                case "$arg" in
                --site) after_site=yes ;;
                -*) ;;
                *) positional=$((positional + 1)) ;;
                esac
            done
            ((positional <= 1)) ||
                die "a password is never an argument here: give user reset-password the password on standard input"
            return 0
        fi
        [[ "${!i}" == -* ]] || return 0
    done
}

# Ask Kubernetes to remove a work pod; never waits, never fails the caller.
remove() {
    kubectl -n "$site" delete pod "$1" --ignore-not-found --wait=false >/dev/null 2>&1 ||
        echo "work-pod.sh: could not remove pod $1 in $site; its deadline ends it (work-pod.sh $site stop $1)" >&2
}

# Make a work pod named $1 and wait until it can run a command. CREATED is set
# once the cluster has taken it, and only then: a create refused (a name that
# another run's pod already has) must never lead to that pod's removal.
CREATED=""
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
    CREATED=yes
    # A new node may be started for it and the image pulled: minutes, not seconds.
    if ! kubectl -n "$site" wait --for=condition=Ready "pod/$name" --timeout=600s >/dev/null; then
        kubectl -n "$site" get pod "$name" -o wide >&2 || true
        return 1
    fi
}

new_name() {
    printf 'trovato-work-%s-%s' "$(date -u +%Y%m%d%H%M%S)" "$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')"
}

case "$mode" in
run)
    [[ $# -gt 0 ]] || die "$usage"
    refuse_secret_arguments "$@"
    name="$(new_name)"
    # Removed however this ends: lib.sh turns Ctrl-C and a kill into an exit.
    # An interrupt while the create is on its way may leave the pod the
    # cluster took; its deadline ends it.
    trap 'rm -rf "$PRIVATE_DIR"; [[ -z "$CREATED" ]] || remove "$name"' EXIT
    make_pod "$name" || die "the work pod for $site did not start"
    status=0
    kubectl -n "$site" exec -i "pod/$name" -- ./trovato "$@" || status=$?
    exit "$status"
    ;;
start)
    [[ $# -eq 0 ]] || die "$usage"
    name="$(new_name)"
    started=""
    trap 'rm -rf "$PRIVATE_DIR"; [[ -n "$started" || -z "$CREATED" ]] || remove "$name"' EXIT
    make_pod "$name" || die "the work pod for $site did not start"
    started=yes
    echo "work-pod.sh: pod $name is ready; remove it with: $0 $site stop $name" >&2
    echo "kubectl --context $KUBE_CONTEXT -n $site exec -i pod/$name --"
    ;;
stop)
    [[ $# -eq 1 ]] || die "$usage"
    name="$1"
    [[ "$name" =~ $NAME_PATTERN ]] || die "'$name' is not a work pod's name: only a pod work-pod.sh made is removed"
    # The pod on standard output, what kubectl says besides (a warning, an
    # error) apart: a warning before the JSON must not make a work pod look
    # like something else.
    if ! out="$(kubectl -n "$site" get pod "$name" -o json 2>"$PRIVATE_DIR/get.err")"; then
        err="$(cat "$PRIVATE_DIR/get.err")"
        [[ "$err" == *NotFound* ]] || die "could not ask the cluster about pod $name: $err"
        echo "work-pod.sh: no pod $name in $site" >&2
        exit 0
    fi
    cat "$PRIVATE_DIR/get.err" >&2
    [[ "$(jq -r '.metadata.labels | "\(.["app.kubernetes.io/name"]) \(.["app.kubernetes.io/component"])"' <<<"$out")" == "trovato work" ]] ||
        die "pod $name in $site is not a work pod: it is not removed"
    kubectl -n "$site" delete pod "$name" --ignore-not-found --wait=false >/dev/null
    echo "work-pod.sh: pod $name is removed" >&2
    ;;
*) die "$usage" ;;
esac
