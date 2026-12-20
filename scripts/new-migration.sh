#!/usr/bin/env bash
#
# Write a new, empty kernel migration with a version no other branch picks, or
# give a migration your branch added a fresh version.
#
#   scripts/new-migration.sh <name>                 # crates/kernel/migrations/<version>_<name>.sql
#   scripts/new-migration.sh --renumber <file>      # move your branch's migration to a fresh version
#
# THE RULE (B623). sqlx records each kernel migration under the 14 digit number
# before the first `_` of its file name and applies them in that order; two
# files with one number fail every startup with a primary key error. Versions
# used to be chosen by hand as the last one plus one, so two branches open at
# once each took the same "next" number and the second to land broke every job.
# The version is now:
#
#   * the current UTC time to the second, `date -u +%Y%m%d%H%M%S`, when that
#     sorts after every existing version;
#   * otherwise, because `main` already holds versions dated in the future, the
#     newest existing version plus a random 1 to 3600 seconds, carried as a
#     time (so 20261231003601 plus 90 s is 20261231003731).
#
# Either way it sorts after every version in the tree, which keeps sqlx's order
# on a fresh install equal to the order an upgraded database applied them in.
# Two branches collide only when created in the same second, or, while the
# newest version is still in the future, with chance 1 in 3600; the duplicate
# version test (`migration_versions_are_unique`, crates/kernel/src/migration_rule.rs)
# catches that in the pull request, before any database test runs.
#
# --renumber is how a branch fixes a collision or a version that no longer sorts
# after `main` (scripts/migration-version-check.sh): it renames that file to a
# fresh version (with `git mv` when tracked). It refuses a file already on
# origin/main, since an installed database records those versions; renumber
# only what your own branch added.
#
# For tests: MIGRATIONS_DIR (default crates/kernel/migrations), and
# NEW_MIGRATION_NOW and NEW_MIGRATION_OFFSET to fix the clock and the random
# offset.
#
# Bash 3.2 safe: no date arithmetic from date(1), whose flags differ between
# GNU and BSD; the carry is done here.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dir="${MIGRATIONS_DIR:-$root/crates/kernel/migrations}"

die() {
    echo "new-migration: $*" >&2
    exit 1
}

usage() {
    sed -n '3,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

# Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's algorithm).
days_from_civil() {
    local y=$1 m=$2 d=$3 era yoe doy doe mm
    if [ "$m" -le 2 ]; then y=$((y - 1)); fi
    era=$((y / 400))
    yoe=$((y - era * 400))
    if [ "$m" -gt 2 ]; then mm=$((m - 3)); else mm=$((m + 9)); fi
    doy=$(((153 * mm + 2) / 5 + d - 1))
    doe=$((yoe * 365 + yoe / 4 - yoe / 100 + doy))
    echo $((era * 146097 + doe - 719468))
}

# YYYYMMDD of a day count from days_from_civil.
civil_from_days() {
    local z=$(($1 + 719468)) era doe yoe y doy mp d m
    era=$((z / 146097))
    doe=$((z - era * 146097))
    yoe=$(((doe - doe / 1460 + doe / 36524 - doe / 146096) / 365))
    y=$((yoe + era * 400))
    doy=$((doe - (365 * yoe + yoe / 4 - yoe / 100)))
    mp=$(((5 * doy + 2) / 153))
    d=$((doy - (153 * mp + 2) / 5 + 1))
    if [ "$mp" -lt 10 ]; then m=$((mp + 3)); else m=$((mp - 9)); fi
    if [ "$m" -le 2 ]; then y=$((y + 1)); fi
    printf '%04d%02d%02d' "$y" "$m" "$d"
}

# Seconds since the epoch of a 14 digit version. Fields past their range (two
# early versions have a minute of 90 and a second of 65) carry, as a time would.
to_seconds() {
    local v=$1 days
    days="$(days_from_civil $((10#${v:0:4})) $((10#${v:4:2})) $((10#${v:6:2})))"
    echo $((days * 86400 + 10#${v:8:2} * 3600 + 10#${v:10:2} * 60 + 10#${v:12:2}))
}

from_seconds() {
    local s=$1
    printf '%s%02d%02d%02d' "$(civil_from_days $((s / 86400)))" \
        $((s % 86400 / 3600)) $((s % 3600 / 60)) $((s % 60))
}

# The newest version in the directory, or 0 when it holds none.
newest_version() {
    local newest=0 f base v
    for f in "$dir"/*.sql; do
        [ -e "$f" ] || continue
        base="${f##*/}"
        v="${base%%_*}"
        case "$v" in
            [0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]) ;;
            *) continue ;;
        esac
        if [ $((10#$v)) -gt "$newest" ]; then newest=$((10#$v)); fi
    done
    echo "$newest"
}

next_version() {
    local now newest offset version
    now="${NEW_MIGRATION_NOW:-$(date -u +%Y%m%d%H%M%S)}"
    printf '%s\n' "$now" | grep -Eq '^[0-9]{14}$' || die "the clock gave '$now', not 14 digits"
    newest="$(newest_version)"
    if [ $((10#$now)) -gt "$newest" ]; then
        version="$now"
    else
        offset="${NEW_MIGRATION_OFFSET:-$((RANDOM % 3600 + 1))}"
        version="$(from_seconds $(($(to_seconds "$newest") + offset)))"
    fi
    [ $((10#$version)) -gt "$newest" ] ||
        die "computed $version, which does not sort after the newest version $newest"
    echo "$version"
}

check_name() {
    printf '%s\n' "$1" | grep -Eq '^[a-z0-9]+(_[a-z0-9]+)*$' ||
        die "'$1' is not a name: lower case letters, digits and single underscores"
}

[ $# -ge 1 ] || usage
[ -d "$dir" ] || die "no migrations directory at $dir"

case "$1" in
    -h | --help) usage ;;
    --renumber)
        [ $# -eq 2 ] || usage
        file="$2"
        [ -f "$file" ] || die "no file $file"
        file_dir="$(cd "$(dirname "$file")" && pwd)"
        [ "$file_dir" = "$(cd "$dir" && pwd)" ] || die "$file is not in $dir"
        base="${file##*/}"
        rest="${base#*_}"
        [ "$rest" != "$base" ] || die "$base has no <version>_<name>.sql form"
        rel="${file_dir#"$root"/}/$base"
        if git -C "$root" rev-parse --verify --quiet origin/main > /dev/null &&
            git -C "$root" cat-file -e "origin/main:$rel" 2> /dev/null; then
            die "$rel is on origin/main; an installed database records its version, so it is never renumbered. Renumber the migration your branch added instead."
        fi
        version="$(next_version)"
        target="$file_dir/${version}_$rest"
        if git -C "$root" ls-files --error-unmatch "$rel" > /dev/null 2>&1; then
            git -C "$root" mv "$rel" "${file_dir#"$root"/}/${version}_$rest"
        else
            mv "$file" "$target"
        fi
        echo "${target#"$root"/}"
        ;;
    -*) usage ;;
    *)
        [ $# -eq 1 ] || usage
        name="$1"
        check_name "$name"
        version="$(next_version)"
        target="$dir/${version}_$name.sql"
        [ ! -e "$target" ] || die "$target already exists"
        printf -- '-- %s\n' "$name" > "$target"
        echo "${target#"$root"/}"
        ;;
esac
