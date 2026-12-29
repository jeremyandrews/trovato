#!/usr/bin/env bash
# Deploy a release of one site: the migration Job, then the new image
# (BG10, docs/deployment/upgrades.md).
#
#   deploy/aws/scripts/deploy.sh <site> <image@sha256:digest>
#
# Calls kubectl only, no AWS CLI and no provider API (decision 8); the
# kubeconfig platform.sh writes needs an Identity Center session, the
# break-glass one (break-glass.sh) does not.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need kubectl awk jq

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

echo "== checking that $image may migrate the schema"
says="$(ask_image "$site" "$image" check '"migrate", "--check"')" ||
    die "$image may not migrate $site's schema (above); nothing has changed. If it skips releases, deploy each one named above in order, or stop the site and migrate first (README, Deploying and rolling back)"
floor="$(sed -n 's/^Rollback floor: //p' <<<"$says")"
oldest="$(sed -n 's/^Previous release: //p' <<<"$says")"
[[ -n "$floor" && -n "$oldest" ]] || die "$image did not say its previous release and rollback floor; nothing has changed"
# For rollback.sh: the oldest release that runs on the schema this one leaves,
# and the newest security release this one contains.
marks=("trovato.io/previous-release=$oldest")
[[ "$floor" == none ]] || marks+=("trovato.io/rollback-floor=$floor")
# The check above goes by the schema. After a rollback, or in a rollout that has
# not finished, servers older than the schema still run: ask what each one runs.
pods="$(kubectl -n "$site" get pods -l app.kubernetes.io/name=trovato,app.kubernetes.io/component=server -o json)" ||
    die "could not list $site's servers; nothing has changed"
running="$(jq -r '[.items[] | select(.status.phase | IN("Succeeded", "Failed") | not) | .spec.containers[0].image] | unique[]' <<<"$pods")"
for old in $running; do
    [[ "$old" != "$image" ]] || continue
    release="$(image_release "$site" "$old")" || die "the running $old did not say which release it is; nothing has changed"
    grep -qxE "(Release|Previous release): ${release//./\\.}" <<<"$says" ||
        die "$site has servers running $release, which cannot run on the schema of $image. Nothing has changed. Finish the rollout or deploy the releases between them in order, or stop the site first (README, Deploying and rolling back)"
done
# Before the migration: were this script cut off after it, a rollback would
# otherwise go by the marks of the release before.
if site_has "$site" deployment; then
    kubectl -n "$site" annotate deployment/trovato "${marks[@]}" --overwrite >/dev/null
fi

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
        zone_by_zone "$site"
    fi
    kubectl -n "$site" set image deployment/trovato "trovato=$image"
else
    # The first release of a site (add-site.sh): the servers start only now,
    # on a migrated schema, and with the mail plugin their settings name.
    if [[ -f "$dir/mail-job.yaml.template" ]]; then
        "$AWS_DIR/scripts/mail-setup.sh" "$site" "$image"
    fi
    kubectl apply -f "$dir/50-deployment.yaml"
    kubectl -n "$site" annotate deployment/trovato "${marks[@]}" --overwrite >/dev/null
fi
# A new release ends any rollback that stopped half way (rollback.sh).
kubectl -n "$site" annotate deployment/trovato kubernetes.io/change-cause="deploy $image" trovato.io/rolling-back-from- --overwrite
kubectl -n "$site" rollout status deployment/trovato --timeout=15m
if [[ -f "$dir/85-cron.yaml" ]]; then
    kubectl apply -f "$dir/85-cron.yaml"
fi
drill_follows "$site" "$image"
echo "deployed $image to $site; commit $dir/50-deployment.yaml$([[ -f "$dir/85-cron.yaml" ]] && echo " and $dir/85-cron.yaml")"
