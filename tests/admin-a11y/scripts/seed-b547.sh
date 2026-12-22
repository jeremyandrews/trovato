#!/usr/bin/env bash
# Add the holiday house the B547 checks read (specs/b547.spec.mjs): 21 photos
# of three rooms drawn by two gallery spreads whose lightbox is one page wide
# sequence, a gallery that keeps its own, six places with coordinates drawn
# with the `open_in_maps` look, and a tile in the `sticky_bar` region.
#
#   TROVATO=target/debug/trovato scripts/seed-b547.sh
#
# Run from the repository root after seed-site.sh has migrated the site. The
# photos are the B478f fixture photos, copied under the names the files
# below register (photo-sources.txt: source, then name).
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"
FIXTURES="tests/admin-a11y/fixtures/b547"
PHOTOS="tests/admin-a11y/fixtures/b478f/photos"
UPLOADS="${UPLOADS_DIR:-./uploads}"

mkdir -p "$UPLOADS/b547"
while read -r source name; do
    [ -n "$source" ] && cp "$PHOTOS/$source" "$UPLOADS/b547/$name"
done < "$FIXTURES/photo-sources.txt"
"$TROVATO" config import "$FIXTURES/config"
"$TROVATO" import "$FIXTURES/house.ndjson" --in-process
