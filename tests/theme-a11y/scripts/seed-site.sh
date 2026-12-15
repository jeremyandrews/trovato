#!/usr/bin/env bash
# Prepare a site for the Theme accessibility job: migrate DATABASE_URL, write
# the theme demo (`trovato generate --demo themes`, five sites at
# <name>.demo.test), open registration so the register page is a form, and
# put every demo site on THEME with its defaults.
#
#   TROVATO=target/debug/trovato THEME=foglio THEME_A11Y_PASSWORD=… \
#       tests/theme-a11y/scripts/seed-site.sh
#
# Run from the repository root against an empty database, with
# TENANT_RESOLUTION_METHOD=host; the CI job runs exactly this.
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"
: "${THEME:?set THEME}"
: "${THEME_A11Y_PASSWORD:?set THEME_A11Y_PASSWORD}"

"$TROVATO" migrate
"$TROVATO" generate --demo themes --admin-password "$THEME_A11Y_PASSWORD"
"$TROVATO" config import "$(dirname "$0")/../config"
for site in sailing family kernel photos magazine; do
    "$TROVATO" theme set "$site.demo.test" "$THEME"
done
