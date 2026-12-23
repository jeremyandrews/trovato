#!/usr/bin/env bash
# Prepare a site for the Theme accessibility job: migrate DATABASE_URL, write
# the theme demo (`trovato generate --demo themes`, seven sites at
# <name>.demo.test) with the farm stay's price list and gallery tiles and the
# project site's docs tiles, open registration so the register page is a
# form, and put every demo site on THEME with its defaults.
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
# Gathers are the network's; the tiles that show them are the farm stay's.
"$TROVATO" config import assets/demo/venue/network
"$TROVATO" config import --site venue assets/demo/venue/site
"$TROVATO" locale import --language it assets/demo/it.po
"$TROVATO" config import "$(dirname "$0")/../config"
# A slogan beside the project's name, for a theme that draws a project's
# front page: the others set it in the name's line.
if grep -qs '^signature = "project"' "themes/$THEME/theme.toml"; then
    "$TROVATO" config import --site progetto "$(dirname "$0")/../project"
fi
# A theme made for one site is offered to nobody until an administrator says so.
if grep -qs '^extra_only = true' "themes/$THEME/theme.toml"; then
    for site in sailing family kernel photos magazine venue progetto; do
        "$TROVATO" theme offer "$THEME" "$site"
    done
fi
"$TROVATO" theme set "$(printf '%s.demo.test,' sailing family kernel photos magazine venue)progetto.demo.test" "$THEME"
