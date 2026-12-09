#!/usr/bin/env bash
# Add the photo stories the interactive spread checks read (B478f): a `story`
# item type with a photo, a place and a story; fourteen published stories,
# their photos registered as files; and the gathers that draw them through
# the carousel, gallery, accordion and tabs spreads
# (tests/admin-a11y/specs/spreads.spec.mjs).
#
#   TROVATO=target/debug/trovato scripts/seed-stories.sh
#
# Run from the repository root after seed-site.sh. The photos are copied into
# the site's file store (UPLOADS_DIR, ./uploads by default) and registered
# where they lie, as a migration registers copied files (docs/design/import.md).
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"
FIXTURES="tests/admin-a11y/fixtures/b478f"
UPLOADS="${UPLOADS_DIR:-./uploads}"

mkdir -p "$UPLOADS/b478f"
cp "$FIXTURES"/photos/*.jpg "$UPLOADS/b478f/"
"$TROVATO" config import "$FIXTURES/config"
"$TROVATO" import "$FIXTURES/stories.ndjson" --in-process
