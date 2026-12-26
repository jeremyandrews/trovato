#!/usr/bin/env bash
# Put the metrics collector on the cluster (README, Alerts): Grafana Alloy and
# kube-state-metrics, for every site.
#
#   deploy/aws/scripts/setup-observability.sh <url> <user>                        # asks for the token
#   deploy/aws/scripts/setup-observability.sh <url> <user> --token-file <file>
#   deploy/aws/scripts/setup-observability.sh --render <directory>                # only write the manifests
#   deploy/aws/scripts/setup-observability.sh                                     # with what is stored
#
# <url> and <user> are the remote write address and the user number on the
# stack's Prometheus page in Grafana Cloud, the token an access policy's with
# the one scope metrics:write. Run again after adding a site or changing its
# METRICS_TOKEN. Needs tofu, aws, kubectl and jq.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need jq awk
[[ -n "${INSTALL_JSON:-}" ]] || need tofu

only=""
url=""
if [[ "${1:-}" == --render ]]; then
    only="${2:-}"
    [[ -n "$only" ]] || die "--render <directory>"
elif [[ $# -gt 0 ]]; then
    url="$1" user="${2:-}"
    [[ "$url" =~ ^https://[a-z0-9.-]+\.grafana\.net/api/prom/push$ ]] || die "'$url' is not the remote write address (https://....grafana.net/api/prom/push)"
    [[ "$user" =~ ^[0-9]+$ ]] || die "'$user' is not the user number beside the address"
    shift 2
    token="$(read_typed --token-file "Grafana's access policy token" '^glc_[A-Za-z0-9+/=_-]{20,}$' "$@")"
fi

json="$(install_json)"
o="$(jq -e .observability <<<"$json")" || die "the install has no observability output yet: apply first"
AWS_REGION="$(jq -r .region <<<"$json")"
COLLECTOR_SECRET="$(jq -r .secret_name <<<"$o")"
COLLECTOR_SECRETS_ROLE="$(jq -r .secrets_reader_role <<<"$o")"
export AWS_REGION COLLECTOR_SECRET COLLECTOR_SECRETS_ROLE

# The sites that are on the cluster: one in the settings that was not added
# yet has no namespace and no token.
sites=()
while IFS= read -r site; do
    if [[ -z "$only" ]]; then
        found="$(kubectl get namespace "$site" --ignore-not-found -o name)" || die "could not ask the cluster for $site"
        [[ -n "$found" ]] || continue
    fi
    sites+=("$site")
done < <(jq -r '.sites | keys[]' <<<"$json")
[[ ${#sites[@]} -gt 0 ]] || die "no site is on the cluster yet"

write_manifests() { # write_manifests <directory>
    local site host k="$AWS_DIR/kubernetes/observability"
    mkdir -p "$1/alloy"
    cp "$k/config.alloy" "$1/alloy/"
    for site in "${sites[@]}"; do
        # A name in Alloy's language has no hyphen.
        host="$(jq -er --arg s "$site" '.sites[$s] | .hosted.network_host // .hostnames[0]' <<<"$json")" || die "$site has no host name"
        SITE="$site" ID="${site//-/_}" METRICS_HOST="$host" render "$k/site.alloy" >"$1/alloy/site-$site.alloy"
        SITE="$site" render "$k/site.yaml" >"$1/site-$site.yaml"
    done
    CONFIG_HASH="$(cat "$1"/alloy/*.alloy | openssl dgst -sha256 -r | cut -c1-16)" render "$k/00-observability.yaml" >"$1/00-observability.yaml"
}
if [[ -n "$only" ]]; then
    write_manifests "$only"
    exit 0
fi

need aws kubectl openssl
fields=()
if [[ -n "$url" ]]; then
    fields=(url "$url" user "$user" token "$token")
elif ! has_value "$COLLECTOR_SECRET"; then
    die "the first time, give Grafana's address and user: $0 <url> <user>"
fi
for site in "${sites[@]}"; do
    keys="$(aws secretsmanager get-secret-value --secret-id "$(jq -r --arg s "$site" '.sites[$s].secret_names["app-keys"]' <<<"$json")" --query SecretString --output text)" ||
        die "could not read the keys of $site"
    metrics="$(jq -er .METRICS_TOKEN <<<"$keys")" || die "$site has no METRICS_TOKEN: add one of 32 characters or more to its app-keys"
    fields+=("metrics-$site" "$metrics")
done
merge_secret "$COLLECTOR_SECRET" "${fields[@]}"
unset fields keys metrics token

dir="$PRIVATE_DIR/observability"
write_manifests "$dir"
# The config before the Deployment that a change of it restarts: the other way
# round, the new collector could start on the old config and keep it. The first
# time there is no namespace yet, and the collector waits for its config.
config() { kubectl -n trovato-observability create configmap alloy --from-file="$dir/alloy" --dry-run=client -o yaml | kubectl apply -f -; }
there="$(kubectl get namespace trovato-observability --ignore-not-found -o name)" || die "could not ask the cluster for trovato-observability"
[[ -z "$there" ]] || config
kubectl apply -f "$dir/00-observability.yaml"
[[ -n "$there" ]] || config
for site in "${sites[@]}"; do kubectl apply -f "$dir/site-$site.yaml"; done
kubectl -n trovato-observability annotate externalsecret collector "force-sync=$(date +%s)" --overwrite >/dev/null
kubectl -n trovato-observability wait --for=condition=Ready externalsecret/collector --timeout=5m
kubectl -n trovato-observability rollout status deployment/kube-state-metrics --timeout=5m
kubectl -n trovato-observability rollout status deployment/alloy --timeout=5m
echo "the metrics of ${sites[*]} go to Grafana"
