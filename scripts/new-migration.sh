#!/usr/bin/env bash
#
# Write a new, empty kernel migration with a version no other branch is likely
# to pick, or give migrations your branch added fresh versions.
#
#   scripts/new-migration.sh <name>                     # crates/kernel/migrations/<version>_<name>.sql
#   scripts/new-migration.sh --renumber <file>...       # move your branch's migrations to fresh versions
#
# THE RULE (B623). sqlx records each kernel migration under the 14 digit number
# before the first `_` of its file name and applies them in that order; two
# files with one number fail every startup with a primary key error. Versions
# used to be chosen by hand as the last one plus one, so two branches open at
# once each took the same "next" number and the second to land broke every job.
# The version is now the later of the current UTC time to the second
# (`date -u +%Y%m%d%H%M%S`) and the newest existing version, plus a random 1 to
# 3600 seconds, carried as a time (so 20261231003601 plus 90 s is
# 20261231003731).
#
# It sorts after every version in the tree, which keeps sqlx's order on a fresh
# install equal to the order an upgraded database applied them in. No scheme
# without a shared counter makes two independent branches distinct by
# construction; this one needs them to start from the same second (or the same
# newest version, while that is dated in the future) and draw the same offset,
# 1 in 3600. The window is an hour, not a day, because while `main`'s newest
# version is in the future each landed migration moves it on by half the window
# on average, and the real clock has to catch up. The rare collision left is
# caught in the pull request, before any database test runs, by
# `scripts/migration-version-check.sh --duplicates` and the unit test
# `migration_versions_are_unique` (crates/kernel/src/migration_rule.rs).
#
# --renumber is how a branch fixes a collision or a version that no longer sorts
# after `main` (scripts/migration-version-check.sh): it renames each file, in
# their present order, to a fresh version (with `git mv` when tracked), so the
# branch's migrations keep their order relative to each other. It refuses a file
# already on origin/main, since an installed database records those versions,
# and refuses when another migration of this branch sorts after the first file
# named but is not named itself, since moving only the earlier one would run it
# after the later. It needs origin/main to tell the branch's files from
# `main`'s; fetch it first.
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
    sed -n '3,7p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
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

# The version of a migration file name, or nothing when it has none.
version_of() {
    local base="${1##*/}" v
    v="${base%%_*}"
    case "$v" in
        [0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]) echo "$v" ;;
    esac
}

next_version() {
    local now newest offset start version
    now="${NEW_MIGRATION_NOW:-$(date -u +%Y%m%d%H%M%S)}"
    [[ "$now" =~ ^[0-9]{14}$ ]] || die "the clock gave '$now', not 14 digits"
    newest="$(newest_version)"
    start="$(to_seconds "$now")"
    if [ "$newest" -gt 0 ] && [ "$(to_seconds "$(printf '%014d' "$newest")")" -gt "$start" ]; then
        start="$(to_seconds "$(printf '%014d' "$newest")")"
    fi
    # Two draws of $RANDOM (0 to 32767 each), so the offset is close to uniform.
    offset="${NEW_MIGRATION_OFFSET:-$(((RANDOM * 32768 + RANDOM) % 3600 + 1))}"
    [[ "$offset" =~ ^[0-9]+$ ]] || die "the offset '$offset' is not a number"
    version="$(from_seconds $((start + offset)))"
    [ $((10#$version)) -gt "$newest" ] ||
        die "computed $version, which does not sort after the newest version $newest"
    echo "$version"
}

# [[ =~ ]] anchors ^ and $ to the whole argument, so a name with a newline
# in it fails here rather than reaching the file.
check_name() {
    [[ "$1" =~ ^[a-z0-9]+(_[a-z0-9]+)*$ ]] ||
        die "'$1' is not a name: lower case letters, digits and single underscores"
}

# Whether a path relative to the repository is on origin/main.
on_main() {
    git -C "$root" cat-file -e "origin/main:$1" 2> /dev/null
}

renumber() {
    local file file_dir abs_dir rel v first_v="" first_file="" sorted f fv base rest version target missing=""
    git -C "$root" rev-parse --verify --quiet origin/main > /dev/null ||
        die "no origin/main to tell this branch's migrations from main's; run git fetch origin main"
    abs_dir="$(cd "$dir" && pwd)"
    for file in "$@"; do
        [ -f "$file" ] || die "no file $file"
        file_dir="$(cd "$(dirname "$file")" && pwd)"
        [ "$file_dir" = "$abs_dir" ] || die "$file is not in $dir"
        base="${file##*/}"
        v="$(version_of "$base")"
        [ -n "$v" ] && [ "${base#*_}" != "$base" ] || die "$base has no <version>_<name>.sql form"
        rel="${abs_dir#"$root"/}/$base"
        if on_main "$rel"; then
            die "$rel is on origin/main; an installed database records its version, so it is never renumbered. Renumber the migration your branch added instead."
        fi
        if [ -z "$first_v" ] || [ $((10#$v)) -lt $((10#$first_v)) ]; then
            first_v="$v"
            first_file="$base"
        fi
    done
    # The file names, sorted by version then name: the order sqlx applies them in.
    sorted="$(for file in "$@"; do printf '%s\n' "${file##*/}"; done | sort -u)"
    # Every other migration of this branch at or after the earliest named one
    # has to move too, or it would now run before a migration it came after.
    for f in "$abs_dir"/*.sql; do
        [ -e "$f" ] || continue
        base="${f##*/}"
        fv="$(version_of "$base")"
        [ -n "$fv" ] || continue
        [ $((10#$fv)) -ge $((10#$first_v)) ] || continue
        printf '%s\n' "$sorted" | grep -Fqx -- "$base" && continue
        on_main "${abs_dir#"$root"/}/$base" && continue
        missing="$missing $base"
    done
    if [ -n "$missing" ]; then
        local all
        all="$(printf '%s\n' "$sorted" $missing | sort -u | sed "s|^|${abs_dir#"$root"/}/|" | tr '\n' ' ')"
        die "this branch's${missing} sorts after $first_file and is not being renumbered, so it would run first; renumber them together, in order: scripts/new-migration.sh --renumber ${all% }"
    fi
    while IFS= read -r base; do
        [ -n "$base" ] || continue
        rest="${base#*_}"
        version="$(next_version)"
        rel="${abs_dir#"$root"/}"
        target="$abs_dir/${version}_$rest"
        [ ! -e "$target" ] || die "$target already exists"
        if git -C "$root" ls-files --error-unmatch "$rel/$base" > /dev/null 2>&1; then
            git -C "$root" mv "$rel/$base" "$rel/${version}_$rest"
        else
            mv "$abs_dir/$base" "$target"
        fi
        echo "${target#"$root"/}"
        # Each later file takes its version after this one's, so the order holds.
    done <<< "$sorted"
}

[ $# -ge 1 ] || usage
[ -d "$dir" ] || die "no migrations directory at $dir"

case "$1" in
    -h | --help) usage ;;
    --renumber)
        [ $# -ge 2 ] || usage
        shift
        renumber "$@"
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
