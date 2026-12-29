#!/usr/bin/env bash
# Put the previous image of one site back (BG10): the schema stays, because
# every migration keeps the previous release working (expand, then
# contract). Never roll the schema back. A release older than that previous
# one, or than the newest security release deployed here, is refused
# (deploy.sh records both).
#
#   deploy/aws/scripts/rollback.sh <site>                       # the release before this one
#   deploy/aws/scripts/rollback.sh <site> <image@sha256:digest> # a named image
#
# kubectl and a kubeconfig only (decision 8).
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need kubectl jq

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
floor="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.metadata.annotations.trovato\.io/rollback-floor}')"
oldest="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.metadata.annotations.trovato\.io/previous-release}')"
if [[ -n "$floor$oldest" ]]; then
    release="$(image_release "$site" "$image")" || die "$image did not say which release it is; nothing has changed"
    # An empty mark sorts before every release.
    older_than() { [[ "$(printf '%s\n' "$1" "$release" | sort -V | head -n 1)" != "$1" ]]; }
    ! older_than "$floor" ||
        die "$image is release $release, and $floor fixed a security hole that it would reopen. Nothing has changed. Go forward instead: deploy a release from $floor on, with the fix, with deploy.sh"
    ! older_than "$oldest" ||
        die "$image is release $release, and the schema supports none older than $oldest. Nothing has changed. Deploy a fixed release with deploy.sh, or restore the backup from before the upgrade"
fi
running="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
if [[ "$running" == "$image" ]]; then
    # A rollback that stopped (a rollout that timed out, an interrupted run)
    # set the image and recorded the release it left: finish it, never go
    # forward to that release.
    from="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.metadata.annotations.trovato\.io/rolling-back-from}')"
    [[ -n "$from" ]] || die "$site's Deployment already names $image"
    echo "finishing the rollback of $site from $from to $image"
else
    from="$running"
    kubectl -n "$site" annotate deployment/trovato "trovato.io/rolling-back-from=$from" --overwrite >/dev/null
    zone_by_zone "$site"
    kubectl -n "$site" set image deployment/trovato "trovato=$image"
    kubectl -n "$site" annotate deployment/trovato kubernetes.io/change-cause="rollback to $image" --overwrite >/dev/null
fi
kubectl -n "$site" rollout status deployment/trovato --timeout=15m
# A hosted site's cron runs the same image: bring it back first, so that when
# this stops the release left is not yet recorded and a rerun finishes the
# rollback.
now="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
sed -i.bak -E "s#^( +image: ).*#\1$now#" "$SITES_DIR/$site/50-deployment.yaml" && rm -f "$SITES_DIR/$site/50-deployment.yaml.bak"
cron=""
if [[ -f "$SITES_DIR/$site/85-cron.yaml" ]]; then
    sed -i.bak -E "s#^( +image: ).*#\1$now#" "$SITES_DIR/$site/85-cron.yaml" && rm -f "$SITES_DIR/$site/85-cron.yaml.bak"
    kubectl apply -f "$SITES_DIR/$site/85-cron.yaml"
    cron=" and $SITES_DIR/$site/85-cron.yaml"
fi
drill_follows "$site" "$now"
# The way back is the release it left, recorded only once the rollback is up.
kubectl -n "$site" annotate deployment/trovato "trovato.io/previous-image=$from" "trovato.io/rolling-back-from-" --overwrite >/dev/null
echo "$site runs $now; commit $SITES_DIR/$site/50-deployment.yaml$cron"
