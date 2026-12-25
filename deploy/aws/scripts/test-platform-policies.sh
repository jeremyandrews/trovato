#!/usr/bin/env bash
# What only a Kubernetes API server can say, asked of a real one: which role a
# SecretStore may name (platform/secretstore-policy.yaml), and what an admin's
# break-glass token may do (break-glass.sh). K3s's API server runs in one
# container with no node, so nothing is scheduled; the External Secrets
# definitions are stand-ins that take any field. Needs docker, kubectl and jq.
#
#   deploy/aws/scripts/test-platform-policies.sh
set -euo pipefail

AWS=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$AWS/../.." && pwd)
K3S="${K3S_IMAGE:-ghcr.io/jeremyandrews/ci-mirror/k3s:v1.35.0-k3s1@sha256:10464930d9bad0c06aef9830e84cd4019c24ed44d5eab594efb7416119097248}"
WORK=$(mktemp -d)
RUN="trovato-policies-test-$$"
trap 'docker rm -f "$RUN" >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT
# shellcheck source=../../../scripts/ci-retry.sh
source "$ROOT/scripts/ci-retry.sh"
retry "docker pull k3s" docker pull -q "$K3S" >/dev/null

FAILS=0
says() { # says <name> <want: ok, or a part of the refusal> <command...>
    local name="$1" want="$2" got=ok
    shift 2
    "$@" >"$WORK/out" 2>&1 || got="$(cat "$WORK/out")"
    if [[ "$want" == ok && "$got" == ok ]] || [[ "$want" != ok && "$got" == *"$want"* ]]; then echo "ok   $name"; else
        echo "FAIL $name: want [$want] got [$got]"
        FAILS=$((FAILS + 1))
    fi
}

docker run -d --name "$RUN" --privileged --tmpfs /run -p 127.0.0.1::6443 "$K3S" server --disable-agent \
    --disable=traefik,servicelb,metrics-server,local-storage,coredns --tls-san=127.0.0.1 >/dev/null
export KUBECONFIG="$WORK/kubeconfig" KUBE_CONTEXT=default
for _ in $(seq 60); do
    ! docker exec "$RUN" cat /etc/rancher/k3s/k3s.yaml >"$KUBECONFIG" 2>/dev/null ||
        ! kubectl --server="https://$(docker port "$RUN" 6443 | head -1)" get namespace default >/dev/null 2>&1 || break
    sleep 1
done
kubectl config set-cluster default --server="https://$(docker port "$RUN" 6443 | head -1)" >/dev/null
kubectl get namespace default >/dev/null

# ---- SecretStores ----

crd() { # crd <group> <version> <Kind> <plural> <scope>
    jq -n --arg g "$1" --arg v "$2" --arg k "$3" --arg p "$4" --arg s "$5" '{apiVersion: "apiextensions.k8s.io/v1", kind: "CustomResourceDefinition",
        metadata: {name: "\($p).\($g)"}, spec: {group: $g, scope: $s, names: {kind: $k, plural: $p},
        versions: [{name: $v, served: true, storage: true, schema: {openAPIV3Schema: {type: "object", "x-kubernetes-preserve-unknown-fields": true}}}]}}'
}
{
    crd external-secrets.io v1 SecretStore secretstores Namespaced
    crd external-secrets.io v1 ClusterSecretStore clustersecretstores Cluster
    crd generators.external-secrets.io v1alpha1 ECRAuthorizationToken ecrauthorizationtokens Namespaced
} | kubectl apply -f - >/dev/null
kubectl wait --for=condition=Established crd --all --timeout=60s >/dev/null
ROLES=arn:aws:iam::111122223333:role/trovato-secrets-
ROLE_PREFIX="$ROLES" bash -c "source '$AWS/scripts/lib.sh'; render '$AWS/kubernetes/platform/secretstore-policy.yaml'" | kubectl apply -f - >/dev/null
for ns in trovato-rs network trovato-dba trovato-drill trovato-observability; do kubectl create namespace "$ns" >/dev/null; done

object() { # object <namespace> <apiVersion> <kind> <spec>
    jq -n --arg n "$1" --arg v "$2" --arg k "$3" --argjson s "$4" '{apiVersion: $v, kind: $k, metadata: {name: "aws", namespace: $n}, spec: $s}' |
        kubectl create --dry-run=server -f -
}
aws_store() { # aws_store <namespace> <role> [<more of the aws block>]
    object "$1" external-secrets.io/v1 SecretStore \
        "$(jq -nc --arg r "$ROLES$2" --argjson m "${3:-null}" '{provider: {aws: ({service: "SecretsManager", region: "eu-south-1", role: $r} + ($m // {}))}}')"
}
# The policy takes a moment to be read after it is made.
for _ in $(seq 30); do
    aws_store network trovato-rs >/dev/null 2>&1 || break
    sleep 1
done
says "a site's store as its own role" ok aws_store network network
for ns in dba drill observability; do says "the platform's $ns store as its own role" ok aws_store "trovato-$ns" "$ns"; done
says "a site's store as another site's role" "may only read AWS as ${ROLES}network" aws_store network trovato-rs
says "a site's store as the database administrator's" "may only read AWS" aws_store network dba
says "its own role, then another's" "no additionalRoles" aws_store network network "{\"additionalRoles\": [\"${ROLES}dba\"]}"
says "another identity to take the role with" "no auth" aws_store network network '{"auth": {"jwt": {"serviceAccountRef": {"name": "x"}}}}'
says "a store with no role" "may only read AWS" object network external-secrets.io/v1 SecretStore '{"provider": {"aws": {"service": "SecretsManager", "region": "eu-south-1"}}}'
says "another provider" "may only read AWS" object network external-secrets.io/v1 SecretStore '{"provider": {"vault": {"server": "https://example.org"}}}'
says "a store for every namespace" "only a namespace's own" object "" external-secrets.io/v1 ClusterSecretStore '{"provider": {}}'
says "a generator, which would hand out a role's session" "only a namespace's own" \
    object network generators.external-secrets.io/v1alpha1 ECRAuthorizationToken "{\"region\": \"eu-south-1\", \"role\": \"${ROLES}dba\"}"

# ---- The break-glass token ----

export INSTALL_JSON OPS_IMAGE="registry.example/ops@sha256:0"
INSTALL_JSON="$(cat "$AWS/scripts/testdata/install-output.json")"
says "a break-glass file" ok bash "$AWS/scripts/break-glass.sh" jeremy "$WORK/one"
sleep 1 # the next token's name is a second later
says "the next month's" ok bash "$AWS/scripts/break-glass.sh" jeremy "$WORK/two"
says "another admin's" ok bash "$AWS/scripts/break-glass.sh" second "$WORK/three"
cp "$WORK/out" "$WORK/said"
says "never over a file that is there" "is there already" bash "$AWS/scripts/break-glass.sh" jeremy "$WORK/two"
says "a file it cannot write" "could not write" bash "$AWS/scripts/break-glass.sh" jeremy "$WORK/no-such-directory/file"
says "and leaves no token of it behind" ok bash -c "[[ \$(kubectl -n trovato-break-glass get secrets -o name | wc -l) -eq 2 ]]"
mkdir "$WORK/bin"
printf '#!/bin/sh\ncase "$*" in *"get namespace "*) exit 1 ;; esac\nexec "%s" "$@"\n' "$(command -v kubectl)" >"$WORK/bin/kubectl"
chmod +x "$WORK/bin/kubectl"
says "a cluster that does not answer is not a site to add later" "could not ask the cluster" \
    env PATH="$WORK/bin:$PATH" bash "$AWS/scripts/break-glass.sh" jeremy "$WORK/four"
says "nothing is said of the token" ok bash -c "! grep -q eyJ '$WORK/said'"
says "the file is its owner's alone" ok bash -c "[[ \"\$(ls -l '$WORK/two')\" == -rw-------* ]]"
says "one token per admin is left" ok bash -c "[[ \$(kubectl -n trovato-break-glass get secrets -o name | wc -l) -eq 2 ]]"

may() { # may <file> <namespace> <verb> <resource>
    KUBECONFIG="$1" kubectl -n "$2" auth can-i "$3" "$4"
}
for want in "patch deployments.apps" "create jobs.batch" "delete jobs.batch" "patch cronjobs.batch" "get pods/log" "patch pods"; do
    # shellcheck disable=SC2086 # a verb and a resource
    says "the token may $want" ok may "$WORK/two" network $want
done
for never in "get secrets" "create pods/exec" "create rolebindings.rbac.authorization.k8s.io" "create secretstores.external-secrets.io" "delete deployments.apps"; do
    # shellcheck disable=SC2086
    says "the token may not $never" no may "$WORK/two" network $never
done
says "nor anything outside the sites" no may "$WORK/two" kube-system get pods
says "nor issue itself another" no may "$WORK/two" trovato-break-glass create secrets
# The token cache of the API server is ten seconds.
for _ in $(seq 20); do
    may "$WORK/one" network patch deployments.apps >/dev/null 2>&1 || break
    sleep 1
done
says "last month's token is dead" "logged in" may "$WORK/one" network patch deployments.apps

# The hourly job's own command: what is past 30 days goes, by its age.
script="$(kubectl -n trovato-break-glass get cronjob expire-tokens -o jsonpath='{.spec.jobTemplate.spec.template.spec.containers[0].command[4]}')"
says "the hourly job deletes no young token" ok bash -euo pipefail -c "$script"
says "both are there still" ok bash -c "[[ \$(kubectl -n trovato-break-glass get secrets -o name | wc -l) -eq 2 ]]"
says "and deletes one past its days" ok bash -euo pipefail -c "sleep 1; ${script/30 \* 86400/0}"
says "none is left" ok bash -c "[[ \$(kubectl -n trovato-break-glass get secrets -o name | wc -l) -eq 0 ]]"

((FAILS == 0)) || { echo "$FAILS check(s) failed"; exit 1; }
echo "all platform policy checks passed"
