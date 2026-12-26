#!/usr/bin/env bash
# Add the places with driving routes the B629 checks read
# (specs/b629.spec.mjs): three towns with the stored route to each from one
# house, drawn by a gather through the `map` spread and, on their item pages,
# by the `map` look.
#
#   TROVATO=target/debug/trovato scripts/seed-b629.sh
#
# Run from the repository root after seed-b627.sh, which installs the fixture
# plugin whose page /tpa/map?routes the checks also read.
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"
FIXTURES="tests/admin-a11y/fixtures/b629"

"$TROVATO" config import "$FIXTURES/config"
"$TROVATO" import "$FIXTURES/places.ndjson" --in-process
