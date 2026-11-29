#!/usr/bin/env bash
# Put the previous image of one site back (BG10): the schema stays, because
# every migration keeps the previous release working (expand, then
# contract). Never roll the schema back.
#
#   deploy/aws/scripts/rollback.sh <site>                       # the release before this one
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
    # The release before the running one, as deploy.sh recorded it (not
    # `rollout undo`: a restart since the deploy made a revision with the
    # same image).
    image="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.metadata.annotations.trovato\.io/previous-image}')"
    [[ -n "$image" ]] || die "$site has no previous image recorded; name one: $0 $site <image@sha256:digest>"
fi
[[ "$image" == *@sha256:* ]] || die "name the image by digest"
running="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
[[ "$running" != "$image" ]] || die "$site's Deployment already names $image (a rollback that did not finish? kubectl -n $site rollout status deployment/trovato)"
kubectl -n "$site" set image deployment/trovato "trovato=$image"
kubectl -n "$site" annotate deployment/trovato kubernetes.io/change-cause="rollback to $image" --overwrite >/dev/null
kubectl -n "$site" rollout status deployment/trovato --timeout=15m
# Recorded only once the rollback is up: a rerun after a rollback that timed
# out goes back to the same release, never forward to the one it left.
kubectl -n "$site" annotate deployment/trovato "trovato.io/previous-image=$running" --overwrite >/dev/null
now="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
sed -i.bak -E "s#^( +image: ).*#\1$now#" "$SITES_DIR/$site/50-deployment.yaml" && rm -f "$SITES_DIR/$site/50-deployment.yaml.bak"
echo "$site runs $now; commit $SITES_DIR/$site/50-deployment.yaml"
