#!/usr/bin/env bash
# Rotate the SES SMTP key, for an install with ses_enabled only (decision 6;
# README, Mail over SES): a second key, its derived password into the shared
# mail secret, every site's servers restarted on it, then the old key
# deleted. Mail keeps going throughout: the old key works until the end.
#
#   deploy/aws/scripts/rotate-smtp-key.sh
#
# Neither the key nor the password is printed. A run that stops partway is
# finished by running it again. Needs tofu, aws, kubectl, jq, openssl and
# perl.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need aws kubectl jq openssl perl
[[ -n "${INSTALL_JSON:-}" ]] || need tofu

json="$(install_json)"
region="$(jq -r .region <<<"$json")"
mail_secret="$(jq -r .shared_secret_names.mail <<<"$json")"
user="$(jq -r '.smtp_user_name // empty' <<<"$json")"
[[ -n "$user" ]] || die "SES is off here (ses_enabled): there is no SMTP key to rotate"

# The user's keys, oldest first.
keys="$(aws iam list-access-keys --user-name "$user" --query 'sort_by(AccessKeyMetadata, &CreateDate)[].AccessKeyId' --output text)"
read -r -a held <<<"$keys"
# What the mail secret holds; its Postmark token is kept.
stored="$(aws secretsmanager get-secret-value --secret-id "$mail_secret" --query SecretString --output text)"
current="$(jq -r .smtp_username <<<"$stored")"

# A second key, stored in the mail secret; old is the key it replaces.
new_key() {
    echo "creating a second key for $user"
    local key secret
    key="$(aws iam create-access-key --user-name "$user" --output json)"
    id="$(jq -r .AccessKey.AccessKeyId <<<"$key")"
    secret="$(jq -r .AccessKey.SecretAccessKey <<<"$key")"
    unset key
    P="$(smtp_password "$secret" "$region")"
    unset secret
    put_secret "$mail_secret" "$(with_fields "$stored" smtp_username "$id" smtp_password "$P")"
    unset P stored
}

case "${#held[@]}" in
    1)
        [[ "${held[0]}" == "$current" ]] || die "$user's one key is not the one in $mail_secret; fix by hand (README, Rotating the SMTP key)"
        old="${held[0]}"
        new_key
        ;;
    2)
        if [[ "${held[1]}" == "$current" ]]; then
            # A run that stopped after storing the new key: finish it (sync,
            # restart, delete the older key).
            id="$current"
            old="${held[0]}"
            echo "resuming: $mail_secret already holds the newer key"
        elif [[ "${held[0]}" == "$current" ]]; then
            # A run that stopped after creating the new key but before
            # storing it: that key's secret is gone and nothing uses it.
            # Delete it, then rotate again.
            echo "deleting ${held[1]}, made by a run that stopped before storing it"
            aws iam delete-access-key --user-name "$user" --access-key-id "${held[1]}"
            old="$current"
            new_key
        else
            die "$user has two keys and neither is in $mail_secret; fix by hand"
        fi
        ;;
    *) die "$user has no access key; run init-secrets.sh" ;;
esac

for site in $(jq -r '.sites | keys[]' <<<"$json"); do
    # A site applied but not yet through add-site.sh has no servers; its
    # secret, if add-site made it, takes the new key at its next hourly sync.
    if ! site_has "$site" deployment; then
        echo "$site: not added yet (no servers), skipped"
        continue
    fi
    # Rendered for Postmark alone, its Secret holds no SMTP login to wait for.
    # One that is to move and has not been rendered again still uses the key.
    if ! mails_over_ses "$site" && [[ -z "$(kubectl -n "$site" get secret trovato -o jsonpath='{.data.SMTP_USERNAME}')" ]]; then
        echo "$site: does not mail over SES, skipped"
        continue
    fi
    echo "$site: syncing the secret and restarting"
    kubectl -n "$site" annotate externalsecret trovato "force-sync=$(date +%s)" --overwrite >/dev/null
    for _ in $(seq 60); do
        now="$(kubectl -n "$site" get secret trovato -o jsonpath='{.data.SMTP_USERNAME}' | openssl base64 -d -A)"
        [[ "$now" == "$id" ]] && break
        sleep 5
    done
    [[ "$now" == "$id" ]] || die "$site's secret did not take the new key in 5 minutes; the old key still works and is kept"
    kubectl -n "$site" rollout restart deployment/trovato
    kubectl -n "$site" rollout status deployment/trovato --timeout=15m
done

[[ "$old" != "$id" ]] || die "refusing to delete $id: it is the key in $mail_secret"
echo "deleting the old key"
aws iam delete-access-key --user-name "$user" --access-key-id "$old"
echo "rotated; send a test mail (an admin's password reset) to check"
