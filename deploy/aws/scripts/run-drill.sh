#!/usr/bin/env bash
# Run one monthly drill now, in the cluster, and follow it (README, The
# drills). setup-drills.sh puts them there.
#
#   deploy/aws/scripts/run-drill.sh restore
#   deploy/aws/scripts/run-drill.sh database|cache|zone-planned|zone-unplanned|pod|node|all
#
# Exits as the drill does. Stopping this only stops following: the drill goes
# on. To stop a drill, delete its Job: it undoes what it did first.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need kubectl jq

what="${1:-}"
case "$what" in
    restore) job=restore-drill ;;
    database | cache | zone-planned | zone-unplanned | pod | node | all) job=failover-drill ;;
    *) die "usage: $0 restore|database|cache|zone-planned|zone-unplanned|pod|node|all" ;;
esac
# Two drills at once would fail each other.
running="$(kubectl -n trovato-drill get jobs -o json | jq -r '.items[] | select((.status.active // 0) > 0) | .metadata.name')"
[[ -z "$running" ]] || die "$running is still running"
name="$what-$(date +%Y%m%d%H%M%S)"
kubectl -n trovato-drill create job "$name" --from="cronjob/$job" --dry-run=client -o json |
    jq --arg what "$what" '(.spec.template.spec.containers[0].env[] | select(.name == "FORCE") | .value) = "yes"
        | (.spec.template.spec.containers[0].env[] | select(.name == "DRILL") | .value) = $what' |
    kubectl apply -f -
# `kubectl wait` fails at once when there is no pod yet.
for _ in $(seq 60); do
    [[ -z "$(kubectl -n trovato-drill get pods -l "batch.kubernetes.io/job-name=$name" -o name)" ]] || break
    sleep 1
done
kubectl -n trovato-drill wait --for=condition=PodReadyToStartContainers pod -l "batch.kubernetes.io/job-name=$name" --timeout=10m
until kubectl -n trovato-drill logs -f "job/$name" -c drill 2>/dev/null; do sleep 3; done
wait_job trovato-drill "$name" 300
