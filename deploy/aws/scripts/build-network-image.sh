#!/usr/bin/env bash
# Build a hosted network's image: the kernel image with the external catalogue
# (deploy/hosted/catalogue.toml) on top, pushed to the site's ECR repository
# for both architectures (README, A hosted network).
#
#   deploy/aws/scripts/build-network-image.sh <site> <kernel image@sha256:digest>
#
# The kernel image ships only this repository's plugins, and that is all a
# stock site needs (trovato.rs is one: its content and types are config). While
# the catalogue lists no plugin, the network's image is the kernel image itself,
# copied to the site's repository, digest and all.
#
# A hosted network whose site has a plugin of its own lists it in the
# catalogue. deploy/hosted/build-catalogue.sh builds those plugins, and the
# install appends them to PLUGINS_DIR: the Studio reference install mounts them
# from the host (deploy/hosted/studio/README.md). A pod has no such directory,
# so here they are a layer of the image: /app/plugins-extra, with
# PLUGINS_DIR=/app/plugins:/app/plugins-extra. The layer only copies files,
# so one build serves both architectures (the modules are WebAssembly).
#
# The tag names both inputs, the kernel digest and the catalogue file's
# hash, so a rebuild of the same pair finds the image already there and
# prints its digest without building. It prints the image by digest, for
# add-site.sh and deploy.sh. Needs tofu, aws, jq and docker (with buildx); git,
# cargo and the toolchains each catalogue entry asks for, when there is one.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need tofu aws jq docker shasum

site="${1:-}"
kernel="${2:-}"
[[ -n "$site" && -n "$kernel" ]] || die "usage: $0 <site> <kernel image@sha256:digest>"
check_site "$site"
[[ "$kernel" =~ ^[^@[:space:]]+@sha256:[0-9a-f]{64}$ ]] || die "$kernel is not an image by digest (repository@sha256:...)"

CATALOGUE="${CATALOGUE:-$AWS_DIR/../hosted/catalogue.toml}"
[[ -f "$CATALOGUE" ]] || die "no catalogue at $CATALOGUE"

json="$(install_json)"
s="$(jq -e --arg s "$site" '.sites[$s]' <<<"$json")" || die "no site '$site' in envs/$TROVATO_ENV/terraform.tfvars: add it and apply first"
jq -e '.hosted != null' <<<"$s" >/dev/null || die "$site is not a hosted network (no hosted block): its image is the kernel image"
repo="$(jq -r .repository_url <<<"$s")"
region="$(jq -r .region <<<"$json")"
registry="${repo%%/*}"
repo_name="${repo#*/}"

kernel_digest="${kernel##*@sha256:}"
catalogue_hash="$(shasum -a 256 "$CATALOGUE" | cut -c1-12)"
tag="kernel-${kernel_digest:0:12}-catalogue-$catalogue_hash"

existing() {
    aws ecr describe-images --region "$region" --repository-name "$repo_name" \
        --image-ids imageTag="$tag" --query 'imageDetails[0].imageDigest' --output text 2>/dev/null
}

if digest="$(existing)" && [[ "$digest" == sha256:* ]]; then
    echo "$repo:$tag is already there" >&2
    echo "$repo@$digest"
    exit 0
fi

# The ECR login goes to a docker config of this run's own, in the private
# directory: nothing is left in the operator's credential store.
export DOCKER_CONFIG="$PRIVATE_DIR/docker"
mkdir -p "$DOCKER_CONFIG"
if [[ -d "$HOME/.docker/cli-plugins" ]]; then
    ln -s "$HOME/.docker/cli-plugins" "$DOCKER_CONFIG/cli-plugins"
fi
token="$(aws ecr get-login-password --region "$region")"
printf '{"auths":{"%s":{"auth":"%s"}}}\n' "$registry" \
    "$(printf 'AWS:%s' "$token" | base64 | tr -d '\n')" >"$DOCKER_CONFIG/config.json"
unset token

# No entry: nothing to layer. Copy the kernel image, every architecture of it.
if ! grep -qE '^[[:space:]]*\[\[plugin\]\]' "$CATALOGUE"; then
    echo "== $repo:$tag: the kernel image, unchanged (the catalogue lists no plugin)" >&2
    docker buildx imagetools create --tag "$repo:$tag" "$kernel" >&2
    digest="$(existing)"
    [[ "$digest" == sha256:* ]] || die "the copy to $repo:$tag left no image"
    echo "$repo@$digest"
    exit 0
fi

need git cargo
context="$(mktemp -d "${TMPDIR:-/tmp}/network-image.XXXXXX")"
trap 'rm -rf "$PRIVATE_DIR" "$context"' EXIT

echo "== the catalogue" >&2
CATALOGUE="$CATALOGUE" bash "$AWS_DIR/../hosted/build-catalogue.sh" "$context/plugins-extra" >&2

cat >"$context/Dockerfile" <<EOF
FROM $kernel
COPY plugins-extra/ /app/plugins-extra/
ENV PLUGINS_DIR=/app/plugins:/app/plugins-extra
EOF

echo "== $repo:$tag, linux/amd64 and linux/arm64" >&2
builder="trovato-network-image"
docker buildx inspect "$builder" >/dev/null 2>&1 || docker buildx create --name "$builder" --driver docker-container >/dev/null
docker buildx build --builder "$builder" --platform linux/amd64,linux/arm64 \
    --provenance=false --push -t "$repo:$tag" "$context" >&2

digest="$(existing)"
[[ "$digest" == sha256:* ]] || die "the push of $repo:$tag left no image"
echo "$repo@$digest"
