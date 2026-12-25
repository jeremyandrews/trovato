#!/usr/bin/env bash
# Replace the Postmark server token every site mails with (README, Rotating
# the Postmark token). In Postmark, add a second token to the server first; a
# server takes up to three, so mail keeps going throughout:
#
#   deploy/aws/scripts/rotate-postmark-token.sh                                # asks for it
#   deploy/aws/scripts/rotate-postmark-token.sh --postmark-token-file <file>
#
# Stores the new token, gives it to each site and has the site store it; no
# server restarts. Then delete the old token in Postmark. A run that stops
# partway is finished by running it again with the same token, which is never
# printed and never taken as an argument. Needs tofu, aws, kubectl and jq.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need aws kubectl jq awk openssl
[[ -n "${INSTALL_JSON:-}" ]] || need tofu

read_postmark_token "$@"
json="$(install_json)"
mail_secret="$(jq -r .shared_secret_names.mail <<<"$json")"
has_value "$mail_secret" || die "$mail_secret has no value yet: run init-secrets.sh"
merge_secret "$mail_secret" postmark_server_token "$POSTMARK_TOKEN"

variable=TROVATO_SECRET_VARIABLE_PLUGIN_TROVATO_MAIL_POSTMARK_SERVER_TOKEN_VALUE
for site in $(jq -r '.sites | keys[]' <<<"$json"); do
    if [[ ! -f "$SITES_DIR/$site/mail-job.yaml.template" ]]; then
        echo "$site: its manifests do not take the shared token, skipped (README, Mail)"
        continue
    fi
    if ! site_has "$site" deployment; then
        echo "$site: not added yet (no servers), skipped"
        continue
    fi
    echo "$site: syncing the secret"
    kubectl -n "$site" annotate externalsecret trovato "force-sync=$(date +%s)" --overwrite >/dev/null
    now=""
    for _ in $(seq 60); do
        now="$(kubectl -n "$site" get secret trovato -o jsonpath="{.data.$variable}" | openssl base64 -d -A)"
        [[ "$now" == "$POSTMARK_TOKEN" ]] && break
        sleep 5
    done
    [[ "$now" == "$POSTMARK_TOKEN" ]] || die "$site's secret did not take the new token in 5 minutes; keep the old token in Postmark and run this again"
    "$AWS_DIR/scripts/mail-setup.sh" "$site"
done
unset POSTMARK_TOKEN now
echo "rotated; send a test mail (an admin's password reset), then delete the old token in Postmark"
