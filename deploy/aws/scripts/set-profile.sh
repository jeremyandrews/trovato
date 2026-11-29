#!/usr/bin/env bash
# Switch the platform between its two sizes (ruling 2; README, Sleeping and
# waking the platform):
#
#   deploy/aws/scripts/set-profile.sh sleep
#   deploy/aws/scripts/set-profile.sh launch
#
# Writes envs/<env>/profile.auto.tfvars (commit it: every later apply keeps
# the profile), applies in two steps so the database fails over once and is
# never rebooted as a single instance, then sets every site's replica range.
# No data is touched. Needs tofu, aws, kubectl and jq.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need tofu aws kubectl jq

target="${1:-}"
[[ "$target" == "launch" || "$target" == "sleep" ]] || die "usage: $0 launch|sleep"
[[ -f "$STATE_VARS" ]] || die "$STATE_VARS is missing (README, step 2)"

stamp() { date -u +%H:%M:%SZ; }
db_wait() {
    local id
    id="$(tofu -chdir="$ENV_DIR" output -json install | jq -r '.database_address | split(".")[0]')"
    echo "$(stamp) waiting for $id to be available"
    aws rds wait db-instance-available --db-instance-identifier "$id"
}

printf 'profile = "%s"\n' "$target" >"$ENV_DIR/profile.auto.tfvars"

echo "$(stamp) step 1 of 2: the $target profile, database in its middle size (sleep class, Multi-AZ)"
tofu -chdir="$ENV_DIR" apply -var-file="$STATE_VARS" -var db_transition=true -auto-approve
db_wait

echo "$(stamp) step 2 of 2: the $target profile"
tofu -chdir="$ENV_DIR" apply -var-file="$STATE_VARS" -auto-approve
db_wait

json="$(tofu -chdir="$ENV_DIR" output -json install)"
min="$(jq -r .web_replicas.min <<<"$json")"
max="$(jq -r .web_replicas.max <<<"$json")"
for site in $(jq -r '.sites | keys[]' <<<"$json"); do
    echo "$(stamp) $site: $min to $max servers"
    kubectl -n "$site" patch hpa trovato --type merge -p "{\"spec\":{\"minReplicas\":$min,\"maxReplicas\":$max}}"
    sed -i.bak -E "s/^(  minReplicas: ).*/\1$min/; s/^(  maxReplicas: ).*/\1$max/" "$SITES_DIR/$site/80-scaling.yaml" && rm -f "$SITES_DIR/$site/80-scaling.yaml.bak"
done
echo "$(stamp) the platform is at $target; commit $ENV_DIR/profile.auto.tfvars and $SITES_DIR"
