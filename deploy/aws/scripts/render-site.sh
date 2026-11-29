#!/usr/bin/env bash
# Render one site's manifests from tofu's outputs into deploy/aws/sites/<site>/.
#
#   deploy/aws/scripts/render-site.sh <site> <image@sha256:digest>
#
# Run when a site is added and after an apply that changes what a site uses
# (README, Adding a site). The output is committed; it holds no secret.
# Needs tofu and AWS credentials (it reads the state). deploy.sh and
# rollback.sh do not: they use the committed files.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need jq awk
# The outputs come from tofu unless given (CI renders from a fixture).
[[ -n "${INSTALL_JSON:-}" ]] || need tofu

site="${1:-}"
image="${2:-}"
[[ -n "$site" && -n "$image" ]] || die "usage: $0 <site> <image@sha256:digest>"
check_site "$site"
[[ "$image" == *@sha256:* ]] || die "name the image by digest (repository@sha256:...), never by a tag"

json="$(install_json)"
s="$(jq -e --arg s "$site" '.sites[$s]' <<<"$json")" || die "no site '$site' in envs/$TROVATO_ENV/terraform.tfvars: add it and apply first"

SITE="$site"
export SITE
IMAGE="$image"
export IMAGE
AWS_REGION="$(jq -er .region <<<"$json")"
export AWS_REGION
BUCKET="$(jq -er .bucket <<<"$s")"
export BUCKET
SECRETS_READER_ROLE="$(jq -er .secrets_reader_role <<<"$s")"
export SECRETS_READER_ROLE
SECRET_PREFIX="$(jq -er .name <<<"$json")/$site"
export SECRET_PREFIX
SHARED_PREFIX="$(jq -er .name <<<"$json")/shared"
export SHARED_PREFIX
DB_HOST="$(jq -er .database_address <<<"$json")"
export DB_HOST
DB_NAME="${site//-/_}"
export DB_NAME
REDIS_HOST="$(jq -er .cache_endpoint <<<"$json")"
export REDIS_HOST
REDIS_DB="$(jq -er .redis_db <<<"$s")"
export REDIS_DB
SITE_URL="https://$(jq -er '.hostnames[0]' <<<"$s")"
export SITE_URL
MAIL_FROM="noreply@$(jq -er .mail_domain <<<"$s")"
export MAIL_FROM
CERT_ARN="$(jq -er .certificate_arn <<<"$s")"
export CERT_ARN
ALB_SECURITY_GROUP="$(jq -er .alb_security_group_id <<<"$json")"
export ALB_SECURITY_GROUP
EFS_ID="$(jq -er .efs_id <<<"$json")"
export EFS_ID
EFS_ACCESS_POINT="$(jq -er .efs_access_point_id <<<"$s")"
export EFS_ACCESS_POINT
MIN_REPLICAS="$(jq -er .web_replicas.min <<<"$json")"
export MIN_REPLICAS
MAX_REPLICAS="$(jq -er .web_replicas.max <<<"$json")"
export MAX_REPLICAS
TRUSTED_PROXIES="$(jq -er .trusted_proxies <<<"$json")"
export TRUSTED_PROXIES
LOAD_BALANCER_CIDR="$(jq -er .load_balancer_cidr <<<"$json")"
export LOAD_BALANCER_CIDR
HOST_RULES="$(jq -er '.hostnames[] | "    - host: \(.)\n      http:\n        paths:\n          - path: /\n            pathType: Prefix\n            backend:\n              service:\n                name: trovato\n                port:\n                  name: http"' <<<"$s")"
export HOST_RULES

out="$SITES_DIR/$site"
mkdir -p "$out"
for template in "$AWS_DIR"/kubernetes/site/[0-9]*.yaml; do
    render "$template" >"$out/$(basename "$template")"
done
# deploy.sh fills IMAGE and RELEASE per release; keep the rest.
# shellcheck disable=SC2016 # the literal placeholders are the point
RELEASE='${RELEASE}' IMAGE='${IMAGE}' render "$AWS_DIR/kubernetes/site/migrate-job.yaml" >"$out/migrate-job.yaml.template"
echo "rendered $out"
