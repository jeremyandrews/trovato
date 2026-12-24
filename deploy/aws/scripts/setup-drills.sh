#!/usr/bin/env bash
# Put the monthly drills on the cluster, for one site (README, The drills):
# their image, the load's API token, and the two CronJobs of the namespace
# trovato-drill (kubernetes/drills).
#
#   deploy/aws/scripts/setup-drills.sh <site>                            # asks for the token
#   deploy/aws/scripts/setup-drills.sh <site> --load-token-file <file>
#   deploy/aws/scripts/setup-drills.sh <site> --render <directory>       # only write the manifests
#
# The token is one an administrator of the site makes on their account page
# (API tokens, scope "full", a year): the drills' load opens admin pages and
# writes with it. A stored token is kept; give a file to replace it. Run again
# after a change to a drill, to a zone or to the database. Needs tofu, aws,
# kubectl, jq, curl and docker (with buildx).
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"

site="${1:-}"
[[ -n "$site" ]] || die "usage: $0 <site> [--load-token-file <file>]"
shift
check_site "$site"
only=""
if [[ "${1:-}" == --render ]]; then
    only="${2:-}"
    [[ -n "$only" ]] || die "--render <directory>"
    shift 2
fi
need jq awk
[[ -n "${INSTALL_JSON:-}" ]] || need tofu
token=""
[[ $# -eq 0 ]] || token="$(read_typed --load-token-file "the load's API token" '^[A-Za-z0-9_.-]{20,200}$' "$@")"

json="$(install_json)"
s="$(jq -e --arg s "$site" '.sites[$s]' <<<"$json")" || die "no site '$site' in envs/$TROVATO_ENV/terraform.tfvars"
d="$(jq -e .drills <<<"$json")" || die "the install has no drills output yet: apply first"
get() { jq -r "$1" <<<"$2"; }
AWS_REGION="$(get .region "$json")"
SITE="$site"
SECRET_PREFIX="$(get .name "$json")/$site"
DB_NAME="${site//-/_}"
SOURCE_DB="$(get .db_identifier "$d")"
DB_SUBNET_GROUP="$(get .db_subnet_group "$d")"
DB_SECURITY_GROUP="$(get .db_security_group "$d")"
DB_PARAMETER_GROUP="$(get .db_parameter_group "$d")"
SOURCE_BUCKET="$(get .bucket "$s")"
DRILL_BUCKET="$(get .bucket "$d")"
MORNING_TOPIC_ARN="$(get .morning_topic_arn "$d")"
DRILL_SECRETS_ROLE="$(get .secrets_reader_role "$d")"
LOAD_TOKEN_SECRET="$(get .load_token_secret "$d")"
CACHE_GROUP="$(get .cache_replication_group_id "$json")"
CLUSTER_ARN="$(get .cluster_arn "$d")"
FIS_TEMPLATES="$(jq -c .fis_templates <<<"$d")"
LOAD_HOST="$(get '.hosted.network_host // .hostnames[0]' "$s")"
repo="$(get .ops_repository_url "$d")"
export AWS_REGION SITE SECRET_PREFIX DB_NAME SOURCE_DB DB_SUBNET_GROUP DB_SECURITY_GROUP DB_PARAMETER_GROUP SOURCE_BUCKET \
    DRILL_BUCKET MORNING_TOPIC_ARN DRILL_SECRETS_ROLE LOAD_TOKEN_SECRET CACHE_GROUP CLUSTER_ARN FIS_TEMPLATES LOAD_HOST

# The restored copy runs with the site's own settings (restore-drill.sh then
# points it at the copy's database, files and Valkey).
config="$SITES_DIR/$site/30-config.yaml"
[[ -f "$config" ]] || die "no rendered manifests in $SITES_DIR/$site (render-site.sh)"
write_manifests() { # write_manifests <directory>
    local f
    mkdir -p "$1"
    for f in "$AWS_DIR"/kubernetes/drills/*.yaml; do render "$f" >"$1/$(basename "$f")"; done
    sed -E 's/^  name: trovato$/  name: restore-drill-site/; s/^  namespace: .*/  namespace: trovato-drill/' "$config" >"$1/20-site-config.yaml"
}
if [[ -n "$only" ]]; then
    : "${IMAGE:?} ${OPS_IMAGE:?}"
    write_manifests "$only"
    exit 0
fi

need aws kubectl curl docker shasum
[[ "$(jq -r '.profiles | length' <<<"$json")" -gt 0 ]] || die "the install is not applied"
IMAGE="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
export IMAGE
# Manifests from before the drills keep a lost zone's servers waiting for it,
# and let a drained node take the last server that is served: both zone drills
# would fail.
kubectl -n "$site" get deployment trovato -o json |
    jq -e 'any(.spec.template.spec.topologySpreadConstraints[]?; .maxSkew == 2 and .whenUnsatisfiable == "DoNotSchedule")' >/dev/null &&
    [[ "$(kubectl get namespace "$site" -o json | jq -r '.metadata.labels["eks.amazonaws.com/pod-readiness-gate-inject"] // empty')" == enabled ]] ||
    die "$site runs with manifests from before the drills: render and apply it first (README, The drills)"

# The token first: without it nothing else is worth starting.
if [[ -z "$token" ]] && ! has_value "$LOAD_TOKEN_SECRET"; then
    token="$(read_typed --load-token-file "the load's API token" '^[A-Za-z0-9_.-]{20,200}$')"
fi
if [[ -n "$token" ]]; then
    put_secret "$LOAD_TOKEN_SECRET" "$(with_fields '{}' token "$token")"
    unset token
    echo "stored the load's token in $LOAD_TOKEN_SECRET"
fi

# The image, by a tag that names what is in it: the same files are not built
# again.
inputs=("$AWS_DIR/ops/Dockerfile" "$AWS_DIR"/scripts/{restore-drill,restore-files,restore-site,failover-drill}.sh)
tag="ops-$(cat "${inputs[@]}" | shasum -a 256 | cut -c1-12)"
digest() {
    aws ecr describe-images --region "$AWS_REGION" --repository-name "${repo#*/}" --image-ids imageTag="$tag" \
        --query 'imageDetails[0].imageDigest' --output text 2>/dev/null
}
if ! ops="$(digest)" || [[ "$ops" != sha256:* ]]; then
    echo "== building $repo:$tag"
    ecr_login "${repo%%/*}" "$AWS_REGION"
    docker buildx build --platform linux/arm64 --provenance=false --push -t "$repo:$tag" -f "$AWS_DIR/ops/Dockerfile" "$AWS_DIR"
    ops="$(digest)"
    [[ "$ops" == sha256:* ]] || die "the push of $repo:$tag left no image"
fi
export OPS_IMAGE="$repo@$ops"

write_manifests "$PRIVATE_DIR/drills"
kubectl apply -f "$PRIVATE_DIR/drills/00-drills.yaml"
rds_ca_configmap trovato-drill
# The results so far are kept.
kubectl -n trovato-drill get configmap failover-drill-results >/dev/null 2>&1 ||
    kubectl -n trovato-drill create configmap failover-drill-results
kubectl apply -f "$PRIVATE_DIR/drills"
[[ -z "$(kubectl -n trovato-drill get externalsecret failover-drill -o name)" ]] ||
    kubectl -n trovato-drill annotate externalsecret failover-drill "force-sync=$(date +%s)" --overwrite >/dev/null
kubectl -n trovato-drill wait --for=condition=Ready externalsecret/restore-drill externalsecret/failover-drill --timeout=5m
echo "the drills run monthly for $site; try one now: deploy/aws/scripts/run-drill.sh restore"
