#!/usr/bin/env bash
# Deploy a release of one site: the migration Job, then the new image
# (BG10, docs/deployment/upgrades.md).
#
#   deploy/aws/scripts/deploy.sh <site> <image@sha256:digest>
#
# Needs kubectl and a kubeconfig for the cluster, nothing else: no AWS CLI,
# no console, no provider API (decision 8). Works with the break-glass
# kubeconfig too.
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
kubectl -n "$site" set image deployment/trovato "trovato=$image"
kubectl -n "$site" annotate deployment/trovato kubernetes.io/change-cause="deploy $image" --overwrite
kubectl -n "$site" rollout status deployment/trovato --timeout=15m

# Keep the committed manifest in step, so a later apply of the directory
# does not put the old image back.
sed -i.bak -E "s#^( +image: ).*#\1$image#" "$dir/50-deployment.yaml" && rm -f "$dir/50-deployment.yaml.bak"
echo "deployed $image to $site; commit $dir/50-deployment.yaml"
