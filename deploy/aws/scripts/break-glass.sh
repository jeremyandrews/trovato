#!/usr/bin/env bash
# An admin's break-glass kubeconfig (README, Break glass): a Kubernetes token
# that deploys and rolls back when Identity Center, STS or the console do not
# work. The API server checks it itself, so using it needs no AWS session.
#
#   deploy/aws/scripts/break-glass.sh <admin> <new file>
#
# Every month, by each admin, for themselves: the token lives 30 days, and
# making a new one deletes the admin's older ones. The file it writes holds the
# token: put it in your password manager, then delete it. Nothing is printed.
# Needs an AWS session, tofu, kubectl and jq, and the drills set up (their
# image deletes the tokens past 30 days).
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need jq kubectl
[[ -n "${INSTALL_JSON:-}" ]] || need tofu

admin="${1:-}"
file="${2:-}"
[[ $# -eq 2 && -n "$file" ]] || die "usage: $0 <admin> <new file>"
[[ "$admin" =~ ^[a-z][a-z0-9]{1,19}$ ]] || die "'$admin' is not a name for an account: 2 to 20 of a-z and 0-9, starting with a letter"
[[ ! -e "$file" ]] || die "$file is there already: name a new file"
NS=trovato-break-glass
account="admin-$admin"

json="$(install_json)"
sites=()
while IFS= read -r site; do
    sites+=("$site")
done < <(jq -r '.sites | keys[]' <<<"$json")
[[ ${#sites[@]} -gt 0 ]] || die "the install has no sites"

if [[ -z "${OPS_IMAGE:-}" ]]; then
    OPS_IMAGE="$(kubectl -n trovato-drill get cronjob failover-drill -o jsonpath='{.spec.jobTemplate.spec.template.spec.containers[0].image}')" ||
        die "set up the drills first (setup-drills.sh): their image deletes the tokens past 30 days"
fi
export OPS_IMAGE
render "$AWS_DIR/kubernetes/platform/break-glass.yaml" | kubectl apply -f - >/dev/null
kubectl -n "$NS" create serviceaccount "$account" --dry-run=client -o yaml | kubectl apply -f - >/dev/null

subject=(--serviceaccount="$NS:$account" --dry-run=client -o yaml)
kubectl create clusterrolebinding "trovato-break-glass-$admin" --clusterrole=trovato-break-glass-nodes "${subject[@]}" | kubectl apply -f - >/dev/null
bound=0
for site in "${sites[@]}"; do
    # A site in the settings that was not added yet has no namespace.
    found="$(kubectl get namespace "$site" --ignore-not-found -o name)" || die "could not ask the cluster for $site"
    [[ -n "$found" ]] || continue
    kubectl -n "$site" create rolebinding "break-glass-$admin" --clusterrole=trovato-break-glass "${subject[@]}" | kubectl apply -f - >/dev/null
    last="$site"
    bound=$((bound + 1))
done
((bound > 0)) || die "no site has a namespace on the cluster"

# The API server fills in the token of a Secret of this type. Stopped before
# the file is written, the token goes too.
secret="$account-$(date -u +%Y%m%d%H%M%S)"
trap 'rm -rf "$PRIVATE_DIR"; kubectl -n "$NS" delete secret "$secret" --ignore-not-found >/dev/null' EXIT
jq -n --arg n "$secret" --arg a "$account" '{apiVersion: "v1", kind: "Secret", type: "kubernetes.io/service-account-token",
    metadata: {name: $n, labels: {"trovato.io/break-glass": $a}, annotations: {"kubernetes.io/service-account.name": $a}}}' |
    kubectl -n "$NS" create -f - >/dev/null
made="$PRIVATE_DIR/secret.json"
for _ in $(seq 30); do
    kubectl -n "$NS" get secret "$secret" -o json >"$made"
    ! jq -e '.data.token and .data["ca.crt"]' "$made" >/dev/null || break
    sleep 1
done
jq -e '.data.token' "$made" >/dev/null || die "the cluster gave $secret no token in 30 seconds"
server="$(kubectl config view --minify --raw -o jsonpath='{.clusters[0].cluster.server}')"

# The context has the name the scripts expect, so they work with KUBECONFIG
# set to this file and nothing else. Through files, never an argument.
new="$PRIVATE_DIR/kubeconfig"
jq --arg server "$server" --arg context "$KUBE_CONTEXT" --arg user "$account" '{
    apiVersion: "v1", kind: "Config", "current-context": $context,
    clusters: [{name: $context, cluster: {server: $server, "certificate-authority-data": .data["ca.crt"]}}],
    contexts: [{name: $context, context: {cluster: $context, user: $user}}],
    users: [{name: $user, user: {token: (.data.token | @base64d)}}]}' "$made" >"$new"

# Tried before the older ones go: an admin is never left with none that works.
may() { KUBECONFIG="$new" kubectl -n "$last" auth can-i "$@" >/dev/null 2>&1; }
if ! may patch deployments.apps || ! may create jobs.batch; then
    die "the new token may not deploy to $last: the older ones still work"
fi
if may get secrets; then
    die "the new token may read $last's secrets: it should not; the older ones still work"
fi
(umask 077 && set -o noclobber && cat "$new" >"$file") || die "could not write $file"
trap 'rm -rf "$PRIVATE_DIR"' EXIT
kubectl -n "$NS" get secrets -l "trovato.io/break-glass=$account" -o name | while IFS= read -r old; do
    [[ "$old" == "secret/$secret" ]] || kubectl -n "$NS" delete "$old" >/dev/null
done
echo "$file: $admin's break-glass kubeconfig for $bound site(s), good for 30 days; the older ones are gone"
echo "keep it in your password manager and delete the file"
