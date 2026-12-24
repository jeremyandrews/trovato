#!/usr/bin/env bash
# Deploy a release of one site: the migration Job, then the new image
# (BG10, docs/deployment/upgrades.md).
#
#   deploy/aws/scripts/deploy.sh <site> <image@sha256:digest>
#
# Calls kubectl only, no AWS CLI and no provider API (decision 8); the
# kubeconfig platform.sh writes needs an Identity Center session, the
# break-glass one (part 3) does not.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need kubectl awk

site="${1:-}"
image="${2:-}"
[[ -n "$site" && -n "$image" ]] || die "usage: $0 <site> <image@sha256:digest>"
check_site "$site"
[[ "$image" == *@sha256:* ]] || die "name the image by digest (repository@sha256:...), never by a tag"
dir="$SITES_DIR/$site"
[[ -f "$dir/migrate-job.yaml.template" ]] || die "no rendered manifests in $dir (render-site.sh)"

digest="${image##*@sha256:}"
export IMAGE="$image" RELEASE="${digest:0:12}"
job="migrate-$RELEASE"

echo "== migrating with $image"
# A Job that failed before is deleted, so a retry of the same release runs
# the migrations again instead of reporting the old failure.
if kubectl -n "$site" get job "$job" -o jsonpath='{.status.conditions[?(@.type=="Failed")].status}' 2>/dev/null | grep -q True; then
    kubectl -n "$site" delete job "$job" --wait=true
fi
if ! kubectl -n "$site" get job "$job" >/dev/null 2>&1; then
    render "$dir/migrate-job.yaml.template" | kubectl apply -f -
fi
wait_job "$site" "$job" 900 || die "the migration failed: the running release is untouched (kubectl -n $site logs job/$job)"

echo "== rolling out"
# Keep the committed manifest in step, so a later apply of the directory
# does not put the old image back.
sed -i.bak -E "s#^( +image: ).*#\1$image#" "$dir/50-deployment.yaml" && rm -f "$dir/50-deployment.yaml.bak"
# A hosted site's cron runs the same image.
if [[ -f "$dir/85-cron.yaml" ]]; then
    sed -i.bak -E "s#^( +image: ).*#\1$image#" "$dir/85-cron.yaml" && rm -f "$dir/85-cron.yaml.bak"
fi
# A cluster it cannot ask stops it: read as "no Deployment", it would apply
# the manifest over the running one and lose the way back.
if site_has "$site" deployment; then
    # The image this replaces, for rollback.sh: a restart (a new SMTP key, a
    # new secret) makes a revision with the same image, so "the previous
    # revision" is not the previous release.
    previous="$(kubectl -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
    if [[ "$previous" != "$image" ]]; then
        kubectl -n "$site" annotate deployment/trovato "trovato.io/previous-image=$previous" --overwrite >/dev/null
    fi
    kubectl -n "$site" set image deployment/trovato "trovato=$image"
else
    # The first release of a site (add-site.sh): the servers start only now,
    # on a migrated schema, and with the mail plugin their settings name.
    if [[ -f "$dir/mail-job.yaml.template" ]]; then
        "$AWS_DIR/scripts/mail-setup.sh" "$site" "$image"
    fi
    kubectl apply -f "$dir/50-deployment.yaml"
fi
# A new release ends any rollback that stopped half way (rollback.sh).
kubectl -n "$site" annotate deployment/trovato kubernetes.io/change-cause="deploy $image" trovato.io/rolling-back-from- --overwrite
kubectl -n "$site" rollout status deployment/trovato --timeout=15m
if [[ -f "$dir/85-cron.yaml" ]]; then
    kubectl apply -f "$dir/85-cron.yaml"
fi
# The restore drill runs the copy from the release that serves. It is no part
# of the release: a cluster without the drills, or a session that may not touch
# them, deploys the same.
if [[ "$(kubectl -n trovato-drill get cronjob restore-drill --ignore-not-found -o jsonpath='{.metadata.labels.trovato\.io/site}' 2>/dev/null)" == "$site" ]]; then
    kubectl -n trovato-drill set image cronjob/restore-drill "trovato=$image" || echo "the restore drill still names the previous image: run setup-drills.sh $site" >&2
fi
echo "deployed $image to $site; commit $dir/50-deployment.yaml$([[ -f "$dir/85-cron.yaml" ]] && echo " and $dir/85-cron.yaml")"
