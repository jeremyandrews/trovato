#!/usr/bin/env bash
#
# The release image carries what a site is told it carries (B412): the field
# access reference plugin and the Postmark mail transport, each with its module
# and its manifest, under /app/plugins. It runs as user 10001, never as root
# (B682): that user may write the directories the server writes and nothing else
# of the image, can read all of it, and is told what to do with a volume that
# belongs to root.
# Prints the image's size
# first, so a change to what the image ships shows what it cost.
#
#   ./scripts/ci-check-image-contents.sh trovato-cluster:local
#
# The image is run with its entrypoint replaced by sh, and then as a server that
# stops before it would connect to anything, so no database or Redis is needed.
# DOCKER names the docker command (the scripts test feeds it a stub).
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

# By number, or Kubernetes cannot check runAsNonRoot; an image with no user runs
# as root.
if ! user=$("$DOCKER" image inspect --format '{{.Config.User}}' "$IMAGE"); then
  echo "::error::could not read the user of $IMAGE"
  exit 1
fi
case "${user%%:*}" in
  '' | root | *[!0-9]* | 0*)
    echo "::error::image $IMAGE runs as '${user:-root, because it names no user}': the Dockerfile must end with USER 10001:10001"
    exit 1
    ;;
esac
echo "image $IMAGE runs as user $user"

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
for d in /app/uploads /app/static /app/static/pagefind /app/config /data/uploads /data/pagefind /shared; do
  if [ -w "$d" ]; then echo "writable: $d"; else echo "not writable, and the server writes it: $d"; bad=1; fi
done
for f in /app/trovato /app/plugins /app/templates /app/themes /app/static/css; do
  if [ -w "$f" ] || [ -O "$f" ]; then echo "the server could change it: $f"; bad=1; else echo "read only: $f"; fi
done
if mv /app/static/css /app/static/moved 2>/dev/null; then echo "the server could replace it: /app/static/css"; bad=1; fi
unreadable=$(find /app/ ! -readable)
if [ -n "$unreadable" ]; then echo "not readable: $unreadable"; bad=1; fi
exit $bad
'
if "$DOCKER" run --rm --entrypoint sh "$IMAGE" -c "$CHECK"; then
  echo "image $IMAGE carries the field access reference and Postmark mail plugins, and its user can write what it must and no more"
else
  echo "::error::image $IMAGE lacks a plugin it must carry, or its files have the wrong owner (see above)"
  exit 1
fi

# A volume an image that ran as root wrote. The server looks at it before it
# connects to the database, so the address here is never used.
# refuses <what it is started on> <the chown to name> <docker run arguments>
refuses() {
  local what=$1 chown=$2 out
  shift 2
  if out=$("$DOCKER" run --rm "$@" 2>&1); then
    echo "::error::image $IMAGE started on $what"
    exit 1
  fi
  case "$out" in
    *"$chown"*) echo "image $IMAGE refuses $what and names the chown" ;;
    *)
      printf '%s\n' "$out"
      echo "::error::image $IMAGE did not name the chown for $what (above)"
      exit 1
      ;;
  esac
}
NO_DATABASE=DATABASE_URL=postgres://nobody@127.0.0.1:1/none
refuses "an uploads volume of root's" "chown -R 10001:10001 /app/uploads" \
  --tmpfs /app/uploads:mode=755 -e "$NO_DATABASE" "$IMAGE"
# The index is built in the directory above its own, so a published one needs both.
OWN=uid=10001,gid=10001
refuses "a volume of root's around a published index" "chown 10001:10001 /shared" \
  --tmpfs /shared:mode=755 --tmpfs "/shared/uploads:$OWN" --tmpfs "/shared/pagefind:$OWN" \
  -e DATA_DIR=/shared -e "$NO_DATABASE" --entrypoint sh "$IMAGE" \
  -c 'echo "{}" > /shared/pagefind/pagefind-entry.json && exec ./trovato'
refuses "an index only root may look at" "chown -R 10001:10001 /shared/pagefind" \
  --tmpfs "/shared:$OWN" --tmpfs "/shared/uploads:$OWN" --tmpfs /shared/pagefind:mode=700 \
  -e DATA_DIR=/shared -e "$NO_DATABASE" "$IMAGE"
