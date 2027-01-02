#!/usr/bin/env bash
# Prepare a site for the admin accessibility checks: migrate DATABASE_URL,
# install the plugins whose admin pages the checks cover, and write a small
# generated site (posts, comments, tags, members, and gen_admin).
#
#   TROVATO=target/debug/trovato ADMIN_A11Y_PASSWORD=… scripts/seed-site.sh
#
# Run from the repository root, against an empty database: it is what the CI
# job "Admin accessibility" runs, and the same on a laptop.
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"
: "${ADMIN_A11Y_PASSWORD:?set ADMIN_A11Y_PASSWORD}"

# The plugins with admin pages of their own, and those generate writes for.
# The browser checks read the same list: a 404 from one of these plugins'
# pages is a failure, not a plugin that is off.
read -r -d "" -a PLUGINS < "$(dirname "$0")/seed-plugins.txt" || true

"$TROVATO" migrate
for plugin in "${PLUGINS[@]}"; do
    "$TROVATO" plugin install "$plugin"
done
"$TROVATO" migrate
"$TROVATO" generate --items 40 --comments 60 --tags 24 --users 30 \
    --admin-password "$ADMIN_A11Y_PASSWORD"

# gen_admin signs in with a password alone (see the script for why).
TROVATO="$TROVATO" "$(dirname "$0")/admin-without-second-factor.sh"

# A menu of the site's own: only such a menu has a page to delete it on.
"$TROVATO" config import tests/admin-a11y/fixtures/bg100/config

# Two links in that menu, one under the other (specs/bg15v.spec.mjs).
"$TROVATO" config import tests/admin-a11y/fixtures/bg15v/config

# A shipped content type the site has changed: only such a type can be put back
# as shipped, on a page of its own. The same of the type's search weights, one of
# which it sets.
"$TROVATO" config import tests/admin-a11y/fixtures/bg57s5/config

# The same of a shipped gather, core.all_items.
"$TROVATO" config import tests/admin-a11y/fixtures/bg57s7/config

# Room for form posts at the pace of the checks.
"$TROVATO" config import tests/admin-a11y/fixtures/limits/config

# The photo stories and the gathers the interactive spread checks draw
# (specs/spreads.spec.mjs).
TROVATO="$TROVATO" "$(dirname "$0")/seed-stories.sh"

# The holiday house the page wide lightbox, open in maps and sticky bar
# checks draw (specs/b547.spec.mjs).
TROVATO="$TROVATO" "$(dirname "$0")/seed-b547.sh"

# The maps the B627 checks draw (specs/b627.spec.mjs): the places' item
# pages and a plugin's page with a map.
TROVATO="$TROVATO" "$(dirname "$0")/seed-b627.sh"

# The stages the stage review and publish screens show (B430).
TROVATO="$TROVATO" "$(dirname "$0")/seed-stages.sh"

# The long pages in sections the section menu checks draw (specs/b626.spec.mjs).
TROVATO="$TROVATO" "$(dirname "$0")/seed-b626.sh"

# The lists with their maps the B628 checks draw (specs/b628.spec.mjs).
TROVATO="$TROVATO" "$(dirname "$0")/seed-b628.sh"

# The places with driving routes the B629 checks draw (specs/b629.spec.mjs).
TROVATO="$TROVATO" "$(dirname "$0")/seed-b629.sh"

# A second language and an item translated into it, for the translation
# screens (BG167d).
"$(dirname "$0")/seed-translation.sh"
