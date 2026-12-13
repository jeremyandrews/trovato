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

cleanup() {
    for m in network database install; do
        rm -rf "$MODULES/$m/.terraform" "$MODULES/$m/.terraform.lock.hcl"
    done
}
trap cleanup EXIT

for m in network database install; do
    echo "-- tofu test modules/$m"
    cp "$LOCK" "$MODULES/$m/.terraform.lock.hcl"
    "$TOFU" -chdir="$MODULES/$m" init -backend=false -input=false -lockfile=readonly >/dev/null
    "$TOFU" -chdir="$MODULES/$m" test
done
