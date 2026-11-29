#!/usr/bin/env bash
# Once per install, after the first apply (README, step 7): the Valkey AUTH
# token and the SES SMTP credentials, the two secrets every site shares.
# Each site's own secrets are made by add-site.sh. Only secrets without a
# value are written, so this is safe to run again; rotating is part of the
# rotation script (decision 6).
#
#   deploy/aws/scripts/init-secrets.sh
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need tofu aws jq openssl

json="$(install_json)"
region="$(jq -r .region <<<"$json")"
redis_secret="$(jq -r .shared_secret_names.redis <<<"$json")"
mail_secret="$(jq -r .shared_secret_names.mail <<<"$json")"
group="$(jq -r .cache_replication_group_id <<<"$json")"
smtp_user="$(jq -r .smtp_user_name <<<"$json")"

if has_value "$redis_secret"; then
    echo "$redis_secret already has a value"
else
    token="$(random_hex 32)"
    # Store first: if the cache step fails, a rerun sets the same token.
    put_secret "$redis_secret" "$(T="$token" jq -nc '{token: env.T}')"
    echo "setting the Valkey AUTH token on $group (ROTATE, then SET)"
    for strategy in ROTATE SET; do
        # The token goes through a file, never the command line.
        file="$(umask 077 && mktemp "${TMPDIR:-/tmp}/auth.XXXXXX")"
        printf 'ReplicationGroupId: "%s"\nAuthToken: "%s"\nAuthTokenUpdateStrategy: %s\nApplyImmediately: true\n' \
            "$group" "$token" "$strategy" >"$file"
        aws elasticache modify-replication-group --cli-input-yaml "file://$file" >/dev/null
        rm -f "$file"
        aws elasticache wait replication-group-available --replication-group-id "$group"
    done
fi

if has_value "$mail_secret"; then
    echo "$mail_secret already has a value"
else
    echo "creating the SES SMTP key for $smtp_user"
    key="$(aws iam create-access-key --user-name "$smtp_user" --output json)"
    id="$(jq -r .AccessKey.AccessKeyId <<<"$key")"
    secret="$(jq -r .AccessKey.SecretAccessKey <<<"$key")"
    unset key
    export U="$id"
    P="$(smtp_password "$secret" "$region")"
    export P
    put_secret "$mail_secret" "$(jq -nc '{smtp_username: env.U, smtp_password: env.P}')"
    unset U P
    unset secret
fi
echo "shared secrets ready"
