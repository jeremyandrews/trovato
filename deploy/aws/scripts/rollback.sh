#!/usr/bin/env bash
# Put the previous image of one site back (BG10): the schema stays, because
# every migration keeps the previous release working (expand, then
# contract). Never roll the schema back.
#
#   deploy/aws/scripts/rollback.sh <site>                       # the previous revision
#   deploy/aws/scripts/rollback.sh <site> <image@sha256:digest> # a named image
#
# kubectl and a kubeconfig only (decision 8).
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need kubectl

site="${1:-}"
image="${2:-}"
[[ -n "$site" ]] || die "usage: $0 <site> [image@sha256:digest]"
check_site "$site"

if [[ -z "$image" ]]; then
    kubectl -n "$site" rollout undo deployment/trovato
else
    [[ "$image" == *@sha256:* ]] || die "name the image by digest"
    kubectl -n "$site" set image deployment/trovato "trovato=$image"
fi
kubectl -n "$site" rollout status deployment/trovato --timeout=15m
now="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
sed -i.bak -E "s#^( +image: ).*#\1$now#" "$SITES_DIR/$site/50-deployment.yaml" && rm -f "$SITES_DIR/$site/50-deployment.yaml.bak"
echo "$site runs $now; commit $SITES_DIR/$site/50-deployment.yaml"
