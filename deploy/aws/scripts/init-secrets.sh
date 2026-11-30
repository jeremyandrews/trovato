#!/usr/bin/env bash
# Once per install, after the first apply (README, step 7): the Valkey AUTH
# token and the SES SMTP credentials, the two secrets every site shares.
# Each site's own secrets are made by add-site.sh. Only secrets without a
# value are written (the AUTH token is set again, unchanged), so this is safe to run again; rotating is part of the
# rotation script (decision 6).
#
#   deploy/aws/scripts/init-secrets.sh
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need aws jq openssl perl
[[ -n "${INSTALL_JSON:-}" ]] || need tofu

json="$(install_json)"
region="$(jq -r .region <<<"$json")"
redis_secret="$(jq -r .shared_secret_names.redis <<<"$json")"
mail_secret="$(jq -r .shared_secret_names.mail <<<"$json")"
group="$(jq -r .cache_replication_group_id <<<"$json")"
smtp_user="$(jq -r .smtp_user_name <<<"$json")"

# The Valkey AUTH token. What the cluster says decides, not whether the
# secret has a value: a run that stored the token and then failed at the
# cluster is finished by the next run with the same token.
set_token() {
    local strategy="$1" file
    # The token goes through a file, never the command line.
    file="$PRIVATE_DIR/auth.yaml"
    printf 'ReplicationGroupId: "%s"\nAuthToken: "%s"\nAuthTokenUpdateStrategy: %s\nApplyImmediately: true\n' \
        "$group" "$token" "$strategy" >"$file"
    if ! aws elasticache modify-replication-group --cli-input-yaml "file://$file" >/dev/null; then
        rm -f "$file"
        die "could not set the AUTH token on $group ($strategy); run this again. (AWS refuses SET once the token is required: if a SET succeeded and only recording it in $redis_secret failed, set \"required\": true there by hand.)"
    fi
    rm -f "$file"
    aws elasticache wait replication-group-available --replication-group-id "$group"
}
# The secret records how far the token got: `{"token": ..., "required":
# true}` once SET has made it required. AWS accepts SET only while the token
# is optional (after ROTATE) or there are two
# (https://docs.aws.amazon.com/AmazonElastiCache/latest/dg/auth.html), so a
# finished SET must never be sent again, and AuthTokenEnabled alone cannot
# tell "optional" from "required".
store_token() {
    put_secret "$redis_secret" "$(T="$token" R="$1" jq -nc '{token: env.T, required: (env.R == "true")}')"
}
required=false
if has_value "$redis_secret"; then
    stored="$(aws secretsmanager get-secret-value --secret-id "$redis_secret" --query SecretString --output text)"
    token="$(jq -r .token <<<"$stored")"
    required="$(jq -r '.required // false' <<<"$stored")"
    unset stored
else
    token="$(random_hex 32)"
    store_token false
fi
if [[ "$required" == "true" ]]; then
    echo "Valkey already requires the AUTH token in $redis_secret"
else
    enabled="$(aws elasticache describe-replication-groups --replication-group-id "$group" --query 'ReplicationGroups[0].AuthTokenEnabled' --output text)"
    if [[ "$enabled" != "True" ]]; then
        # No token yet: ROTATE accepts connections with and without it, then
        # SET requires it.
        echo "setting the Valkey AUTH token on $group (ROTATE, then SET)"
        set_token ROTATE
    fi
    # After ROTATE (this run's or a stopped run's) the token is optional.
    set_token SET
    store_token true
    echo "Valkey requires the AUTH token in $redis_secret"
fi
unset token

if has_value "$mail_secret"; then
    echo "$mail_secret already has a value"
else
    # A key that exists while the secret is empty was made by a run that
    # stopped before storing it: its secret is lost and nothing uses it.
    for stray in $(aws iam list-access-keys --user-name "$smtp_user" --query 'AccessKeyMetadata[].AccessKeyId' --output text); do
        echo "deleting $stray, made by a run that stopped before storing it"
        aws iam delete-access-key --user-name "$smtp_user" --access-key-id "$stray"
    done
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
