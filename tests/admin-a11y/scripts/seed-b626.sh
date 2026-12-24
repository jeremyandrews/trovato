#!/usr/bin/env bash
# Add the long pages the B626 section menu checks read (specs/b626.spec.mjs):
# a coast path guide in eight sections with a section menu in the sticky bar
# and a second, two level one in the second sidebar, and a garden note with
# a two level menu in Content top only, and a harbour walk in four sections
# with a section menu in the sticky bar alone.
#
#   TROVATO=target/debug/trovato scripts/seed-b626.sh
#
# Run from the repository root after seed-site.sh has migrated the site.
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"
FIXTURES="tests/admin-a11y/fixtures/b626"

"$TROVATO" config import "$FIXTURES/config"
"$TROVATO" import "$FIXTURES/guide.ndjson" --in-process
