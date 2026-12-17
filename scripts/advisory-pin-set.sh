#!/usr/bin/env bash
#
# Write a commit of the RustSec advisory database into .cargo/advisory-db-pin,
# keeping the file's commentary and replacing the dated note and the commit id.
# What .github/workflows/advisory-pin-bump.yml runs every day; by hand it is the
# same thing:
#
#   scripts/advisory-pin-set.sh                       # the database head, today
#   scripts/advisory-pin-set.sh COMMIT [YYYY-MM-DD]   # a given commit and date
#
# It only writes the file. Whether the new pin is safe to land is the question
# scripts/security-audit.sh answers, and the pin never moves past a finding.
set -euo pipefail

advisory_db_url="https://github.com/rustsec/advisory-db.git"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
pin_file="$root/.cargo/advisory-db-pin"

die() {
    echo "advisory-pin-set: $*" >&2
    exit 1
}

commit="${1:-}"
date="${2:-$(date -u +%F)}"
if [ -z "$commit" ]; then
    commit="$(git ls-remote "$advisory_db_url" HEAD | cut -f1)"
fi
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || die "not a 40-character commit id: '$commit'"
[[ "$date" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || die "not a YYYY-MM-DD date: '$date'"
[ -f "$pin_file" ] || die "no pin at ${pin_file#"$root"/}"

# The commentary is every line before the dated note ("# Set ...") or, in a file
# that has none, before the commit id. The dated note and the commit id are what
# change; everything after the commit id was never meant to be there.
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
awk '/^# Set / || /^[0-9a-f]{40}$/ { exit } { print }' "$pin_file" > "$tmp"
# The commentary ends with a bare "#" separating it from the note.
[ "$(tail -n 1 "$tmp")" = "#" ] || echo "#" >> "$tmp"
{
    echo "# Set $date to the head of the advisory database that day, by"
    echo "# .github/workflows/advisory-pin-bump.yml or scripts/advisory-pin-set.sh."
    echo "$commit"
} >> "$tmp"
cat "$tmp" > "$pin_file"
echo "advisory-pin-set: ${pin_file#"$root"/} set to $commit ($date)"
