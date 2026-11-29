#!/usr/bin/env bash
# Rotate the SES SMTP key, the one long lived key (decision 6; README,
# Rotating the SMTP key): a second key, its derived password into the shared
# mail secret, every site's servers restarted on it, then the old key
# deleted. Mail keeps going throughout: the old key works until the end.
#
#   deploy/aws/scripts/rotate-smtp-key.sh
#
# Neither the key nor the password is printed. A run that stops partway is
# finished by running it again. Needs tofu, aws, kubectl, jq,
# openssl and xxd.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need tofu aws kubectl jq openssl xxd

json="$(install_json)"
region="$(jq -r .region <<<"$json")"
mail_secret="$(jq -r .shared_secret_names.mail <<<"$json")"
user="$(jq -r .smtp_user_name <<<"$json")"

keys="$(aws iam list-access-keys --user-name "$user" --query 'AccessKeyMetadata[].AccessKeyId' --output text)"
read -r -a held <<<"$keys"
current="$(aws secretsmanager get-secret-value --secret-id "$mail_secret" --query SecretString --output text | jq -r .smtp_username)"

case "${#held[@]}" in
    1)
        [[ "${held[0]}" == "$current" ]] || die "$user's one key is not the one in $mail_secret; fix by hand (README, Rotating the SMTP key)"
        old="${held[0]}"
        echo "creating a second key for $user"
        key="$(aws iam create-access-key --user-name "$user" --output json)"
        id="$(jq -r .AccessKey.AccessKeyId <<<"$key")"
        secret="$(jq -r .AccessKey.SecretAccessKey <<<"$key")"
        unset key
        export U="$id"
        P="$(smtp_password "$secret" "$region")"
        export P
        unset secret
        put_secret "$mail_secret" "$(jq -nc '{smtp_username: env.U, smtp_password: env.P}')"
        unset U P
        ;;
    2)
        # A run that stopped after writing the new key: the secret holds one
        # of the two, the newer. Finish it: sync, restart, delete the other.
        [[ " ${held[*]} " == *" $current "* ]] || die "$user has two keys and neither is in $mail_secret; fix by hand"
        id="$current"
        if [[ "${held[0]}" == "$current" ]]; then old="${held[1]}"; else old="${held[0]}"; fi
        echo "resuming: $mail_secret already holds the new key"
        ;;
    *) die "$user has no access key; run init-secrets.sh" ;;
esac

for site in $(jq -r '.sites | keys[]' <<<"$json"); do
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

echo "deleting the old key"
aws iam delete-access-key --user-name "$user" --access-key-id "$old"
echo "rotated; send a test mail (an admin's password reset) to check"
