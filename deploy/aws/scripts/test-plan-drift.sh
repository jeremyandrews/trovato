#!/usr/bin/env bash
#
# Plan drift guards (BG74): `tofu test` over modules/network, modules/database
# and modules/install against mocked providers (no credentials, no AWS call).
# What AWS adds or reports on its own (GuardDuty's routes, the GuardDuty agent
# settings, the apply method of rds.force_ssl) must not show up as a change in
# the next plan. The provider is the one the environments commit.
#
#   TOFU=/path/to/tofu deploy/aws/scripts/test-plan-drift.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TOFU="${TOFU:-tofu}"
MODULES="$ROOT/deploy/aws/modules"
LOCK="$ROOT/deploy/aws/envs/management/.terraform.lock.hcl"

# shellcheck source=../../../scripts/ci-retry.sh
source "$ROOT/scripts/ci-retry.sh"

BACKUP=$(mktemp -d)
# The provider cache scripts/ci-infra-check.sh shares, or one of this run's.
export TF_PLUGIN_CACHE_DIR="${TF_PLUGIN_CACHE_DIR:-$BACKUP/plugin-cache}"
mkdir -p "$TF_PLUGIN_CACHE_DIR"
cleanup() {
    for m in network database install; do
        rm -rf "$MODULES/$m/.terraform" "$MODULES/$m/.terraform.lock.hcl"
        # Put back whatever the module had before this run.
        if [ -e "$BACKUP/$m/.terraform" ]; then mv "$BACKUP/$m/.terraform" "$MODULES/$m/.terraform"; fi
        if [ -e "$BACKUP/$m/.terraform.lock.hcl" ]; then mv "$BACKUP/$m/.terraform.lock.hcl" "$MODULES/$m/.terraform.lock.hcl"; fi
    done
    rm -rf "$BACKUP"
}
trap cleanup EXIT

for m in network database install; do
    mkdir -p "$BACKUP/$m"
    if [ -e "$MODULES/$m/.terraform" ]; then mv "$MODULES/$m/.terraform" "$BACKUP/$m/.terraform"; fi
    if [ -e "$MODULES/$m/.terraform.lock.hcl" ]; then mv "$MODULES/$m/.terraform.lock.hcl" "$BACKUP/$m/.terraform.lock.hcl"; fi
done

# The production root imports the two default routes into the network module's
# aws_route resources; a wrong address or id would adopt nothing or the wrong route.
PROD="$ROOT/deploy/aws/envs/eu-south-1-prod/main.tf"
check_import() {
    tr -d '\n' <"$PROD" | grep -Eq "import \{ *to = module\.install\.module\.network\.$1 *id = \"$2\" *\}" \
        || { echo "missing import $1 -> $2 in $PROD" >&2; exit 1; }
}
check_import aws_route.public_default 'rtb-0bfacc4557f7598d8_0\.0\.0\.0/0'
check_import aws_route.private_default 'rtb-07e9ca6b500580717_0\.0\.0\.0/0'

for m in network database install; do
    echo "-- tofu test modules/$m"
    cp "$LOCK" "$MODULES/$m/.terraform.lock.hcl"
    retry "tofu init modules/$m" "$TOFU" -chdir="$MODULES/$m" init -backend=false -input=false -lockfile=readonly >/dev/null
    "$TOFU" -chdir="$MODULES/$m" test
done
