#!/usr/bin/env bash
# Finish a restored site before it opens (docs/deployment/restore-runbook.md,
# step 6): delete again every account that was deleted after the restore point,
# and clear the caches. A Job with the servers' own settings and image, while
# there is no server yet: a server started first would serve those accounts.
#
#   deploy/aws/scripts/replay-erasures.sh <site>
#
# Refuses while the site has a server. Safe to run again. kubectl and a
# kubeconfig only.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need kubectl jq

site="${1:-}"
[[ -n "$site" ]] || die "usage: $0 <site>"
check_site "$site"
deployment="$(kubectl -n "$site" get deployment trovato -o json)"
[[ "$(jq '(.spec.replicas // 1) + (.status.replicas // 0)' <<<"$deployment")" == 0 ]] ||
    die "$site has servers: scale it to zero first, or they serve what is to be erased"
job="replay-$(date +%Y%m%d%H%M%S)"
# The Deployment's own pod, once: not labelled a server, so nothing sends it a
# request, and with no probe to wait for.
jq --arg job "$job" '{
    apiVersion: "batch/v1", kind: "Job",
    metadata: {name: $job, namespace: .metadata.namespace, labels: {"app.kubernetes.io/name": "trovato", "app.kubernetes.io/component": "replay"}},
    spec: {backoffLimit: 0, activeDeadlineSeconds: 3600, ttlSecondsAfterFinished: 86400, template: {
        metadata: {labels: {"app.kubernetes.io/name": "trovato", "app.kubernetes.io/component": "replay"}},
        spec: (.spec.template.spec | del(.topologySpreadConstraints) | .restartPolicy = "Never"
            | .containers |= map(select(.name == "trovato") | del(.livenessProbe, .readinessProbe, .startupProbe, .lifecycle, .ports)
                | .command = ["sh", "-ec", "./trovato user replay-erasures; ./trovato cache clear"]))}}}' <<<"$deployment" |
    kubectl apply -f -
wait_job "$site" "$job" 3600 || die "the erasures were not replayed: keep $site closed (kubectl -n $site logs job/$job)"
kubectl -n "$site" logs "job/$job"
echo "$site may open"
