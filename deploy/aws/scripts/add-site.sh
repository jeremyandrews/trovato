#!/usr/bin/env bash
# Put one site on the platform, after it is in envs/<env>/terraform.tfvars and
# applied (README, Adding a site): its secrets, its database and roles, its
# rendered manifests, its namespace, and its first release.
#
#   deploy/aws/scripts/add-site.sh <site> <image@sha256:digest>
#
# Safe to run again: secrets with a value are kept, the database step
# creates only what is missing, manifests are applied, and the release is
# deployed by deploy.sh (with the image the site already runs, once it has
# servers). Needs tofu, aws, kubectl, jq, openssl and curl.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need tofu aws kubectl jq openssl curl awk

site="${1:-}"
image="${2:-}"
[[ -n "$site" && -n "$image" ]] || die "usage: $0 <site> <image@sha256:digest>"
check_site "$site"
# Run again on a site that has servers, it must name the release they run:
# another image would go through deploy.sh and roll the site back (or
# forward) unasked. deploy.sh and rollback.sh change releases.
if site_has "$site" deployment; then
    running="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
    [[ "$running" == "$image" ]] || die "$site runs $running: name that image to run add-site.sh again, or use deploy.sh to change the release"
fi

json="$(install_json)"
s="$(jq -e --arg s "$site" '.sites[$s]' <<<"$json")" || die "no site '$site' in envs/$TROVATO_ENV/terraform.tfvars: add it and apply first"
cert="$(jq -r .certificate_arn <<<"$s")"
region="$(jq -r .region <<<"$json")"
db="${site//-/_}"

# 0. The shared secrets first: a site must never start against a Valkey that
# takes connections without its token.
for shared in redis mail; do
    has_value "$(jq -r --arg k "$shared" '.shared_secret_names[$k]' <<<"$json")" || die "the shared $shared secret is empty: run deploy/aws/scripts/init-secrets.sh first"
done
# And the mail credential its route needs, which render-site.sh puts in its
# Secret: without the property the Secret is never made.
route="$(mail_route "$site")"
held="$(aws secretsmanager get-secret-value --secret-id "$(jq -r .shared_secret_names.mail <<<"$json")" --query SecretString --output text)"
if [[ ",$route," == *,plugin:trovato_mail_postmark,* && -z "$(jq -r '.postmark_server_token // empty' <<<"$held")" ]]; then
    die "the shared mail secret has no Postmark token: run deploy/aws/scripts/init-secrets.sh first"
fi
if [[ ",$route," == *,builtin,* && -z "$(jq -r '.smtp_username // empty' <<<"$held")" ]]; then
    die "$site mails over SES and the shared mail secret has no SMTP key: run deploy/aws/scripts/init-secrets.sh first (README, Mail over SES)"
fi
unset held
# AuthTokenEnabled is true while the token is still optional (after ROTATE);
# init-secrets.sh records "required" in the secret once SET is done.
required="$(aws secretsmanager get-secret-value --secret-id "$(jq -r .shared_secret_names.redis <<<"$json")" --query SecretString --output text | jq -r '.required // false')"
[[ "$required" == "true" ]] || die "Valkey does not require its AUTH token yet: run deploy/aws/scripts/init-secrets.sh first"

# 1. The certificate must be issued before the load balancer can use it.
status="$(aws acm describe-certificate --certificate-arn "$cert" --region "$region" --query Certificate.Status --output text)"
if [[ "$status" != "ISSUED" ]]; then
    echo "The certificate for $site is $status. Add these DNS-only CNAME records in Cloudflare, then run this again:"
    jq -r '.certificate_validation[] | "  \(.name)  CNAME  \(.value)"' <<<"$s"
    exit 1
fi

# 2. Secrets (only those still empty).
secret() { jq -r --arg k "$1" '.secret_names[$k]' <<<"$s"; }
if ! has_value "$(secret db-migrate)"; then
    P="$(random_hex 32)" U="${db}_owner" export P U
    put_secret "$(secret db-migrate)" "$(jq -nc '{username: env.U, password: env.P}')"
fi
if ! has_value "$(secret db-app)"; then
    # _a: rotation alternates between _a and _b (decision 6).
    P="$(random_hex 32)" U="${db}_app_a" export P U
    put_secret "$(secret db-app)" "$(jq -nc '{username: env.U, password: env.P}')"
fi
# ENCRYPTION_KEY: administrators and site owners need a second factor, and an
# authenticator app needs the key (B676).
if ! has_value "$(secret app-keys)"; then
    JWT="$(random_hex 32)" CRON="$(random_hex 24)" METRICS="$(random_hex 24)" HEALTH="$(random_hex 24)" ENC="$(random_hex 32)" export JWT CRON METRICS HEALTH ENC
    put_secret "$(secret app-keys)" "$(jq -nc '{JWT_SECRET: env.JWT, CRON_KEY: env.CRON, METRICS_TOKEN: env.METRICS, HEALTH_TOKEN: env.HEALTH, ENCRYPTION_KEY: env.ENC}')"
else
    # Add an ENCRYPTION_KEY to a secret written without one, keeping every
    # other key as it is. One that is there is never replaced: what it sealed
    # opens with it alone.
    keys="$(aws secretsmanager get-secret-value --secret-id "$(secret app-keys)" --query SecretString --output text)" ||
        die "could not read $(secret app-keys) (nothing is written over it)"
    if [[ -z "$(jq -r '.ENCRYPTION_KEY // empty' <<<"$keys")" ]]; then
        ENC="$(random_hex 32)" export ENC
        put_secret "$(secret app-keys)" "$(jq -c '. + {ENCRYPTION_KEY: env.ENC}' <<<"$keys")"
    fi
    unset keys
    # A hosted site's cron needs CRON_KEY: add it to a secret written without
    # one, keeping every other key as it is.
    if [[ "$(jq -r 'if .hosted then "yes" else "no" end' <<<"$s")" == yes ]]; then
        keys="$(aws secretsmanager get-secret-value --secret-id "$(secret app-keys)" --query SecretString --output text)" ||
            die "could not read $(secret app-keys) (nothing is written over it)"
        if [[ -z "$(jq -r '.CRON_KEY // empty' <<<"$keys")" ]]; then
            CRON="$(random_hex 24)" export CRON
            put_secret "$(secret app-keys)" "$(jq -c '. + {CRON_KEY: env.CRON}' <<<"$keys")"
        fi
        unset keys
    fi
fi
for empty in stripe cloudflare; do
    has_value "$(secret "$empty")" || put_secret "$(secret "$empty")" '{}'
done
unset P U JWT CRON METRICS HEALTH ENC

# 3. Manifests, rendered from tofu's outputs and committed.
"$AWS_DIR/scripts/render-site.sh" "$site" "$image"
dir="$SITES_DIR/$site"

# 4. Namespace, RDS certificate authorities, settings and secrets.
kubectl apply -f "$dir/00-namespace.yaml" -f "$dir/10-serviceaccount.yaml"
rds_ca_configmap "$site"
kubectl apply -f "$dir/20-secrets.yaml" -f "$dir/30-config.yaml"

# 5. The database and roles, as the RDS master user.
SITE="$site"
SECRET_PREFIX="$(jq -r .name <<<"$json")/$site"
DB_HOST="$(jq -r .database_address <<<"$json")"
DB_NAME="$db"
RUN="$(date +%Y%m%d%H%M%S)"
export SITE SECRET_PREFIX DB_HOST DB_NAME RUN
# The master password as it is now: RDS rotates it every 7 days and the
# secret otherwise refreshes hourly.
synced="$(kubectl -n trovato-dba get externalsecret rds-master -o jsonpath='{.status.refreshTime}')"
kubectl -n trovato-dba annotate externalsecret rds-master "force-sync=$(date +%s)" --overwrite >/dev/null
for _ in $(seq 24); do
    [[ "$(kubectl -n trovato-dba get externalsecret rds-master -o jsonpath='{.status.refreshTime}')" != "$synced" ]] && break
    sleep 5
done
render "$AWS_DIR/kubernetes/dba/create-site-job.yaml" | kubectl apply -f -
wait_job trovato-dba "create-site-$site-$RUN" 600 || die "the database step failed (kubectl -n trovato-dba logs job/create-site-$site-$RUN)"

# 6. Everything but the Deployment, then the release through deploy.sh: the
# migrations run before any server starts (deploy.sh applies the Deployment
# the first time).
kubectl -n "$site" wait --for=condition=Ready externalsecret/trovato externalsecret/trovato-migrate --timeout=5m
manifests=()
for f in "$dir"/*.yaml; do
    [[ "$(basename "$f")" == 50-deployment.yaml ]] || manifests+=(-f "$f")
done
kubectl apply "${manifests[@]}"
# A site that is no longer hosted has no 85-cron.yaml: remove the cron and its
# policies a hosted release left, or it keeps posting to the site.
if [[ ! -f "$dir/85-cron.yaml" ]]; then
    kubectl -n "$site" delete cronjob/trovato-cron networkpolicy/trovato-cron-out networkpolicy/trovato-cron-in --ignore-not-found
fi
"$AWS_DIR/scripts/deploy.sh" "$site" "$image"

# The load balancer takes a minute or two to appear after the first Ingress.
alb=""
for _ in $(seq 60); do
    alb="$(kubectl -n "$site" get ingress trovato -o jsonpath='{.status.loadBalancer.ingress[0].hostname}')"
    [[ -n "$alb" ]] && break
    sleep 5
done
[[ -n "$alb" ]] || die "$site is deployed, but its load balancer has no name after 5 minutes (kubectl -n $site describe ingress trovato)"
echo
echo "$site is up behind $alb. In Cloudflare, point each host name at it (CNAME, proxied, SSL Full (strict)):"
jq -r '.hostnames[]' <<<"$s" | sed "s#^#  #; s#\$#  CNAME  $alb#"
echo "Then commit $dir."
