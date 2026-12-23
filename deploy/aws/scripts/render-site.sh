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
# A hosted site (host based tenancy) is its network host and mails from there.
HOSTED="$(jq -r 'if .hosted then "yes" else "no" end' <<<"$s")"
if [[ "$HOSTED" == yes ]]; then
    NETWORK_HOST="$(jq -er .hosted.network_host <<<"$s")"
    export NETWORK_HOST
    BASE_DOMAIN="$(jq -er .hosted.base_domain <<<"$s")"
    export BASE_DOMAIN
    SITE_URL="https://$NETWORK_HOST"
    MAIL_FROM="$(jq -er --arg d "network@$NETWORK_HOST" '.mail_from // $d' <<<"$s")"
else
    SITE_URL="https://$(jq -er '.hostnames[0]' <<<"$s")"
    MAIL_FROM="$(jq -er --arg d "noreply@$(jq -er .mail_domain <<<"$s")" '.mail_from // $d' <<<"$s")"
fi
export SITE_URL MAIL_FROM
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
HOST_RULES="$(jq -er '.hostnames[] | (if startswith("*") then "\"\(.)\"" else . end) | "    - host: \(.)\n      http:\n        paths:\n          - path: /\n            pathType: Prefix\n            backend:\n              service:\n                name: trovato\n                port:\n                  name: http"' <<<"$s")"
export HOST_RULES

out="$SITES_DIR/$site"
mkdir -p "$out"
# The site's mail route (README, Mail): its entry in the committed file
# deploy/aws/mail-transport.json, as SLOT_MAIL_TRANSPORT takes it. No entry:
# SES over SMTP. A site gets its entry only once the plugin is enabled there,
# because a server refuses to start on a plugin that is not.
MAIL_ROUTES="${MAIL_ROUTES:-$AWS_DIR/mail-transport.json}"
MAIL_TRANSPORT="$(jq -r --arg s "$site" '.[$s] // ""' "$MAIL_ROUTES")" || die "could not read $MAIL_ROUTES"
[[ -z "$MAIL_TRANSPORT" || "$MAIL_TRANSPORT" =~ ^(builtin|plugin:[a-z0-9_]+)(,(builtin|plugin:[a-z0-9_]+))*$ ]] ||
    die "$site in $MAIL_ROUTES must be a chain of providers, such as plugin:trovato_mail_postmark"
rm -f "$out/85-cron.yaml"
for template in "$AWS_DIR"/kubernetes/site/[0-9]*.yaml; do
    # The cron is a hosted site's alone.
    [[ "$(basename "$template")" == 85-cron.yaml && "$HOSTED" != yes ]] && continue
    render "$template" >"$out/$(basename "$template")"
    if [[ "$(basename "$template")" == 30-config.yaml && -n "$MAIL_TRANSPORT" ]]; then
        # The SES settings stay only when the built in transport is in the chain.
        keep=no
        [[ ",$MAIL_TRANSPORT," == *,builtin,* ]] && keep=yes
        awk -v mail="$MAIL_TRANSPORT" -v keep="$keep" '
            /^  SMTP_HOST: / { print "  SLOT_MAIL_TRANSPORT: \"" mail "\"" }
            /^  SMTP_(HOST|PORT|ENCRYPTION): / && keep != "yes" { next }
            { print }' "$out/30-config.yaml" >"$out/30-config.yaml.new"
        mv "$out/30-config.yaml.new" "$out/30-config.yaml"
        grep -q '^  SLOT_MAIL_TRANSPORT: ' "$out/30-config.yaml" || die "the template has no SMTP_HOST line to put the mail route at"
    fi
    if [[ "$(basename "$template")" == 30-config.yaml && "$HOSTED" == yes ]]; then
        printf '  TENANT_RESOLUTION_METHOD: "host"\n  NETWORK_HOST: "%s"\n  BASE_DOMAIN: "%s"\n' "$NETWORK_HOST" "$BASE_DOMAIN" >>"$out/30-config.yaml"
    fi
done
# deploy.sh fills IMAGE and RELEASE per release; keep the rest.
# shellcheck disable=SC2016 # the literal placeholders are the point
RELEASE='${RELEASE}' IMAGE='${IMAGE}' render "$AWS_DIR/kubernetes/site/migrate-job.yaml" >"$out/migrate-job.yaml.template"
echo "rendered $out"
