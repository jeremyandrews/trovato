#!/usr/bin/env bash
# Add the lists with their maps the B628 checks read (specs/b628.spec.mjs):
# fifteen real places in two towns, two of them 20 metres apart and one with
# no coordinates, drawn by gathers through the `map` spread (grouped by town, a
# few at a time grouped and not, five shown first, and one with no place).
#
#   TROVATO=target/debug/trovato scripts/seed-b628.sh
#
# Run from the repository root after seed-b627.sh, which installs the fixture
# plugin whose page /tpa/map?cards the checks also read.
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"
FIXTURES="tests/admin-a11y/fixtures/b628"

"$TROVATO" config import "$FIXTURES/config"
"$TROVATO" import "$FIXTURES/places.ndjson" --in-process
