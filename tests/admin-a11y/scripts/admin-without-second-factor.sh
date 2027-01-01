#!/usr/bin/env bash
# Turn off the second factor the network's `administrator` role requires by
# default (B676), with an explicit `requires_second_factor: false` in its config
# file, the way docs/admin-permissions.md tells an operator to.
#
# Why: the accessibility checks and the screenshot scripts sign in as the
# administrator with a password alone, to look at the admin pages, and at
# http://localhost passkeys work, so that administrator would be held on the
# page that sets up a second factor. The default itself is tested by the
# kernel's second_factor_default_test. Never run this against a real site.
#
#   TROVATO=target/debug/trovato tests/admin-a11y/scripts/admin-without-second-factor.sh
#
# Bash 3.2 safe.
set -euo pipefail

TROVATO="${TROVATO:-target/debug/trovato}"
: "${DATABASE_URL:?set DATABASE_URL}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/all" "$work/role"

"$TROVATO" config export "$work/all" > /dev/null
file="$(grep -l '^machine_name: administrator$' "$work"/all/role.*.yml | head -n 1)"
if [ -z "$file" ]; then
    echo "admin-without-second-factor: no administrator role in the export" >&2
    exit 1
fi
grep -v '^requires_second_factor:' "$file" > "$work/role/$(basename "$file")"
echo 'requires_second_factor: false' >> "$work/role/$(basename "$file")"
"$TROVATO" config import "$work/role" > /dev/null
echo "admin-without-second-factor: the administrator role requires no second factor"
