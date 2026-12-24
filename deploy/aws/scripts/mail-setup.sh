#!/usr/bin/env bash
# Turn on mail through Postmark for one site: a Job enables the plugin and
# stores the server token from the site's Secret (kubernetes/site/mail-job.yaml).
#
#   deploy/aws/scripts/mail-setup.sh <site>                       # with the image it runs
#   deploy/aws/scripts/mail-setup.sh <site> <image@sha256:digest> # before its first server
#
# deploy.sh runs it on a site's first release, and rotate-postmark-token.sh
# after a new token. Run it by hand when a site moves from SES to Postmark,
# before the servers get the new settings (README, Mail). Safe to run again.
# kubectl only; the token is never printed.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need kubectl awk

site="${1:-}"
image="${2:-}"
[[ -n "$site" ]] || die "usage: $0 <site> [image@sha256:digest]"
check_site "$site"
template="$SITES_DIR/$site/mail-job.yaml.template"
[[ -f "$template" ]] || die "$site does not mail through Postmark (no $template: README, Mail)"
[[ -n "$image" ]] || image="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
[[ "$image" == *@sha256:* ]] || die "name the image by digest (repository@sha256:...), never by a tag"

# External Secrets may not have brought the token over yet.
variable=TROVATO_SECRET_VARIABLE_PLUGIN_TROVATO_MAIL_POSTMARK_SERVER_TOKEN_VALUE
for n in $(seq 60); do
    [[ -z "$(kubectl -n "$site" get secret trovato -o jsonpath="{.data.$variable}")" ]] || break
    [[ "$n" -lt 60 ]] || die "$site's Secret has no Postmark token after 5 minutes: run init-secrets.sh, then this again"
    sleep 5
done

RUN="$(date +%Y%m%d%H%M%S)"
export IMAGE="$image" RUN
echo "== setting up mail through Postmark"
render "$template" | kubectl apply -f -
wait_job "$site" "mail-$RUN" 600 || die "the mail job failed (kubectl -n $site logs job/mail-$RUN)"
