#!/usr/bin/env bash
# Switch the platform between its two sizes (ruling 2; README, Sleeping and
# waking the platform):
#
#   deploy/aws/scripts/set-profile.sh sleep
#   deploy/aws/scripts/set-profile.sh launch
#
# Applies in two steps so the database fails over once and is
# never rebooted as a single instance, then sets every site's replica range.
# Then it writes envs/<env>/profile.auto.tfvars (commit it: every later
# apply keeps the profile).
# Each apply shows its plan and asks before it changes anything: read it,
# since it also carries any other change waiting in the code. A run that
# stops partway is finished by running it again; a step already done is
# skipped, so a rerun never costs a second failover. No data is touched.
# Needs tofu, aws, kubectl and jq.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need tofu aws kubectl jq

target="${1:-}"
[[ "$target" == "launch" || "$target" == "sleep" ]] || die "usage: $0 launch|sleep"
[[ -f "$STATE_VARS" ]] || die "$STATE_VARS is missing (README, step 2)"

stamp() { date -u +%H:%M:%SZ; }
json="$(install_json)"
id="$(jq -r '.database_address | split(".")[0]' <<<"$json")"
sleep_class="$(jq -r .profiles.sleep.db_instance_class <<<"$json")"
db_state() {
    aws rds describe-db-instances --db-instance-identifier "$id" \
        --query 'DBInstances[0].[DBInstanceClass,MultiAZ]' --output text
}
db_wait() {
    echo "$(stamp) waiting for $id to be available"
    aws rds wait db-instance-available --db-instance-identifier "$id"
}

# The middle step is the sleep class with Multi-AZ on. It is done already
# when going to sleep and the class is the sleep class, or when waking and
# the standby is there.
# A change still running (a run stopped during the conversion) shows the old
# values: wait for it first.
db_wait
read -r class multi_az <<<"$(db_state)"
if [[ "$target" == "sleep" && "$class" == "$sleep_class" ]] || [[ "$target" == "launch" && "$multi_az" == "True" ]]; then
    echo "$(stamp) step 1 of 2 already done ($class, Multi-AZ $multi_az)"
else
    echo "$(stamp) step 1 of 2: the $target profile, database in its middle size (sleep class, Multi-AZ)"
    tofu -chdir="$ENV_DIR" apply -var-file="$STATE_VARS" -var profile="$target" -var db_transition=true
    db_wait
fi

echo "$(stamp) step 2 of 2: the $target profile"
tofu -chdir="$ENV_DIR" apply -var-file="$STATE_VARS" -var profile="$target"
db_wait
# Written only now: a run that stopped earlier leaves the file on the old
# profile, and a plain apply from the middle step goes back to it with one
# failover, never a class change on a single instance.
printf 'profile = "%s"\n' "$target" >"$ENV_DIR/profile.auto.tfvars"

json="$(tofu -chdir="$ENV_DIR" output -var-file="$STATE_VARS" -json install)"
min="$(jq -r .web_replicas.min <<<"$json")"
max="$(jq -r .web_replicas.max <<<"$json")"
for site in $(jq -r '.sites | keys[]' <<<"$json"); do
    if ! site_has "$site" hpa; then
        echo "$(stamp) $site: not added yet, skipped: add-site.sh renders it at $min to $max"
        continue
    fi
    echo "$(stamp) $site: $min to $max servers"
    kubectl -n "$site" patch hpa trovato --type merge -p "{\"spec\":{\"minReplicas\":$min,\"maxReplicas\":$max}}"
    if [[ -f "$SITES_DIR/$site/80-scaling.yaml" ]]; then
        sed -i.bak -E "s/^(  minReplicas: ).*/\1$min/; s/^(  maxReplicas: ).*/\1$max/" "$SITES_DIR/$site/80-scaling.yaml" && rm -f "$SITES_DIR/$site/80-scaling.yaml.bak"
    fi
done
echo "$(stamp) the platform is at $target; commit $ENV_DIR/profile.auto.tfvars and $SITES_DIR"
