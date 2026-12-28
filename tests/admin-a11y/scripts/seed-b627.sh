#!/usr/bin/env bash
# Add the maps the B627 checks read (specs/b627.spec.mjs): the B547 places'
# item pages drawn with the `map` look (one place each), and the fixture
# plugin test_plugin_api, whose themed page /tpa/map writes the map markup
# for four places.
#
#   TROVATO=target/debug/trovato scripts/seed-b627.sh
#
# Run from the repository root after seed-b547.sh. The plugin's wasm is
# built here when it is not there yet; CI builds it with the others (it is in
# fixture-plugins.txt).
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"
FIXTURES="tests/admin-a11y/fixtures/b627"
WASM="plugins/test_plugin_api/test_plugin_api.wasm"

"$TROVATO" config import "$FIXTURES/config"
if [ ! -f "$WASM" ]; then
    cargo build -p test_plugin_api --target wasm32-wasip1 --release
    cp target/wasm32-wasip1/release/test_plugin_api.wasm "$WASM"
fi
"$TROVATO" plugin install test_plugin_api
