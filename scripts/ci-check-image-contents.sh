#!/usr/bin/env bash
#
# The release image carries what a site is told it carries (B412): the field
# access reference plugin and the Postmark mail transport, each with its module
# and its manifest, under /app/plugins.
# Prints the image's size
# first, so a change to what the image ships shows what it cost.
#
#   ./scripts/ci-check-image-contents.sh trovato-cluster:local
#
# The image is run with its entrypoint replaced by sh, so nothing starts and
# no database or Redis is needed. DOCKER names the docker command (the scripts
# test feeds it a stub).
set -euo pipefail

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
  echo "usage: $0 <image>" >&2
  exit 2
fi
IMAGE=$1
DOCKER=${DOCKER:-docker}

if ! bytes=$("$DOCKER" image inspect --format '{{.Size}}' "$IMAGE"); then
  echo "::error::no such image: $IMAGE"
  exit 1
fi
echo "image $IMAGE: $bytes bytes ($((bytes / 1024 / 1024)) MiB)"

# Each line is one requirement, checked inside the image; every failure is
# named before the script exits.
# shellcheck disable=SC2016 # expanded by the shell inside the image, on purpose
CHECK='
bad=0
for f in /app/plugins/trovato_field_access_ref/trovato_field_access_ref.wasm \
         /app/plugins/trovato_field_access_ref/trovato_field_access_ref.info.toml \
         /app/plugins/trovato_mail_postmark/trovato_mail_postmark.wasm \
         /app/plugins/trovato_mail_postmark/trovato_mail_postmark.info.toml; do
  if [ -f "$f" ]; then echo "present: $f"; else echo "missing: $f"; bad=1; fi
done
exit $bad
'
if "$DOCKER" run --rm --entrypoint sh "$IMAGE" -c "$CHECK"; then
  echo "image $IMAGE carries the field access reference and Postmark mail plugins"
else
  echo "::error::image $IMAGE lacks a plugin it must carry (see above)"
  exit 1
fi
