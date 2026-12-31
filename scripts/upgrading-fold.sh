#!/usr/bin/env bash
#
# Fold the upgrade notes in upgrading.d/ into UPGRADING.md.
#
# UPGRADING.md has the newest entry first, so two branches that each add one
# there insert at the same line and conflict. A note is written to its own file
# instead, upgrading.d/<UTC time as YYYYMMDDHHMM>-<branch>.md, and the release
# runs this script to collect them (B575cj). upgrading.d/README.md says how to
# write one.
#
#   scripts/upgrading-fold.sh             # fold them, and delete the files
#   scripts/upgrading-fold.sh --dry-run   # print, change nothing
#
# The notes go above the first `## ` heading of UPGRADING.md, the newest first
# by the time in the name. Each is copied verbatim but for the blank lines at
# its start and end. The entries are not grouped under a release heading: that
# is a later step of the release (docs/RELEASING.md).
#
# Every note is checked before anything is written. One the release could not
# use stops the script with nothing changed: a file with another kind of name,
# a symbolic link or anything else that is not a plain file, an empty one, one
# that does not start with a `## ` title, one with a code block left open, or
# one with a release heading (`## v1.2.3`) outside a code block, below which
# every older entry would read as that release's. With no notes the script
# exits 0 having changed nothing.
set -euo pipefail
export LC_ALL=C

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
notes_dir="$root/upgrading.d"
guide="$root/UPGRADING.md"

die() {
    echo "upgrading-fold: $*" >&2
    exit 1
}

dry_run=0
for arg in "$@"; do
    case "$arg" in
        --dry-run | -n) dry_run=1 ;;
        -h | --help)
            echo "usage: scripts/upgrading-fold.sh [--dry-run]"
            exit 0
            ;;
        *) die "unknown argument: $arg (try --help)" ;;
    esac
done

[ -f "$guide" ] || die "no UPGRADING.md at $guide"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# Every file but the README and hidden ones, so a note with a wrong name is
# refused rather than left behind. Newest first: the names start with the time.
: > "$tmp/notes"
if [ -d "$notes_dir" ]; then
    (cd "$notes_dir" && find . ! -type d ! -path ./README.md ! -name '.*') |
        sed 's|^\./||' | sort -r > "$tmp/notes"
fi
if [ ! -s "$tmp/notes" ]; then
    echo "upgrading-fold: upgrading.d/ holds no notes; nothing to fold."
    exit 0
fi

bad=0
refuse() {
    echo "upgrading-fold: upgrading.d/$1 $2" >&2
    bad=1
}
: > "$tmp/block"
while IFS= read -r note; do
    file="$notes_dir/$note"
    if ! [[ "$note" =~ ^[0-9]{12}-[^/]+\.md$ ]]; then
        refuse "$note" "is not named <UTC time as YYYYMMDDHHMM>-<branch>.md"
        continue
    fi
    if [ -L "$file" ] || [ ! -f "$file" ]; then
        refuse "$note" "is not a plain file"
        continue
    fi
    # The first and last lines that are not blank.
    range="$(awk 'NF { if (!first) first = NR; last = NR } END { if (first) print first, last }' "$file")"
    if [ -z "$range" ]; then
        refuse "$note" "is empty; write the note, or delete the file"
        continue
    fi
    awk -v first="${range% *}" -v last="${range#* }" \
        'NR >= first && NR <= last' "$file" > "$tmp/note"
    if ! grep -qE '^## +[^ ]' <<< "$(head -n 1 "$tmp/note")"; then
        refuse "$note" "does not start with a '## ' title"
    fi
    found="$(awk '/^ *```/ { code = !code; next }
        !code && /^## v[0-9]/ { release = 1 }
        END { print (release ? "release" : ""), (code ? "open" : "") }' "$tmp/note")"
    if [[ "$found" == release* ]]; then
        refuse "$note" "has a release heading; the release adds that to UPGRADING.md"
    fi
    if [[ "$found" == *open ]]; then
        refuse "$note" "has a code block that is not closed"
    fi
    cat "$tmp/note" >> "$tmp/block"
    echo >> "$tmp/block"
done < "$tmp/notes"
[ "$bad" -eq 0 ] || die "nothing changed; upgrading.d/README.md says how to write a note"

at="$(awk '/^## / { print NR; exit }' "$guide")"
[ -n "$at" ] || die "UPGRADING.md has no '## ' heading to put the notes above"

count="$(wc -l < "$tmp/notes" | tr -d ' ')"
if [ "$dry_run" -eq 1 ]; then
    echo "upgrading-fold: would fold $count note(s) into UPGRADING.md, above line $at:"
    sed 's|^|  upgrading.d/|' "$tmp/notes"
    echo
    cat "$tmp/block"
    echo "upgrading-fold: dry run; UPGRADING.md and upgrading.d/ untouched."
    exit 0
fi

{
    head -n "$((at - 1))" "$guide"
    cat "$tmp/block"
    tail -n "+$at" "$guide"
} > "$tmp/guide"
cat "$tmp/guide" > "$guide"
while IFS= read -r note; do
    rm -f "${notes_dir:?}/${note:?}"
done < "$tmp/notes"

echo "upgrading-fold: folded $count note(s) into UPGRADING.md and deleted their files."
echo "upgrading-fold: review the diff before committing."
