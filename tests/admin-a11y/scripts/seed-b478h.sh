#!/usr/bin/env bash
# Add the image set checks' photo grid (B478h): twelve published stories, each
# with one of the CC0 demo photos (assets/demo/SOURCES.md), and a gather that
# draws them as a grid of cards. Needs the `story` type from seed-stories.sh.
#
#   TROVATO=target/release/trovato tests/admin-a11y/scripts/seed-b478h.sh
#
# Run from the repository root. The photos are copied into the site's file
# store (UPLOADS_DIR, ./uploads by default) and registered where they lie.
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"
FIXTURES="tests/admin-a11y/fixtures/b478h"
UPLOADS="${UPLOADS_DIR:-./uploads}"

mkdir -p "$UPLOADS/b478h"
for n in 01 02 03 04 05 06 07 08 09 10 11 12; do
    cp "assets/demo/photo-$n.jpg" "$UPLOADS/b478h/photo-$n.jpg"
done
"$TROVATO" config import "$FIXTURES/config"
"$TROVATO" import "$FIXTURES/stories.ndjson" --in-process
