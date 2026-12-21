#!/usr/bin/env bash
#
# Fail a tree in which two kernel migrations share a version, or a branch whose
# new kernel migration does not sort after every kernel migration on the `main`
# it merges into, or that removes or renames one already there (B623).
#
#   scripts/migration-version-check.sh                  # against origin/main
#   scripts/migration-version-check.sh <base-ref>       # against something else
#   scripts/migration-version-check.sh --duplicates     # shared versions only, no git
#
# CI passes the pull request's base SHA, as for scripts/changelog-check.sh, in
# the Version job; the jobs that run the test suite on a database run
# --duplicates first, so a shared version fails them with this message rather
# than sqlx's primary key error in every test.
#
# WHY ORDER, NOT ONLY UNIQUENESS. sqlx applies the kernel's pending migrations
# in version order and, as `run_kernel` in crates/kernel/src/migrate.rs sets it
# up, applies one numbered below an applied one without complaint. So a branch
# whose migration sorts before one that landed on `main` meanwhile still starts,
# but a database that ran `main` applies the two in the opposite order to a
# fresh install. Requiring every new version to sort after the base's newest
# keeps one order everywhere. The fix is the branch's own: renumber the files it
# added with `scripts/new-migration.sh --renumber <file>...`, never one on `main`.
#
# The unit test `migration_versions_are_unique` in
# crates/kernel/src/migration_rule.rs checks shared versions too, without git.
#
# Bash 3.2 safe; no subprocess per migration.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

migrations="crates/kernel/migrations"

die() {
    echo "migration-version-check: $*" >&2
    exit 1
}

failures=0
fail() {
    echo "migration-version-check: $*" >&2
    failures=$((failures + 1))
}

# Sets `v` to the 14 digit version of a migration path, or to "" when it has none.
version_of() {
    local name="${1##*/}"
    v="${name%%_*}"
    case "$v" in
        [0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]) ;;
        *) v="" ;;
    esac
}

# Every version two files in the working tree share, naming both.
check_duplicates() {
    local f prev_v="" prev_f=""
    for f in "$migrations"/*.sql; do
        [ -e "$f" ] || continue
        version_of "$f"
        [ -n "$v" ] || continue
        # The glob sorts, so files sharing a version are adjacent.
        if [ "$v" = "$prev_v" ]; then
            fail "version $v is used by $prev_f and $f; sqlx refuses a shared version at startup. Renumber the one your branch added, never one already on main: scripts/new-migration.sh --renumber <that file>"
        fi
        prev_v="$v"
        prev_f="$f"
    done
}

finish() {
    if [ "$failures" -gt 0 ]; then
        echo "migration-version-check: $failures problem(s); see CONTRIBUTING.md, \"Adding a kernel migration\"" >&2
        exit 1
    fi
}

if [ "${1:-}" = "--duplicates" ]; then
    check_duplicates
    finish
    echo "migration-version-check: no two kernel migrations share a version"
    exit 0
fi

base="${1:-origin/main}"
git rev-parse --verify --quiet "$base^{commit}" > /dev/null ||
    die "cannot resolve base ref '$base'"
merge_base="$(git merge-base "$base" HEAD)" ||
    die "no merge base between '$base' and HEAD"

check_duplicates

# The newest kernel migration version on the base tip: what the branch lands on.
# -z everywhere: git quotes an unusual path otherwise, and a quoted one would
# not end in .sql.
newest=0
newest_file=""
while IFS= read -r -d '' path; do
    case "$path" in *.sql) ;; *) continue ;; esac
    version_of "$path"
    [ -n "$v" ] || continue
    if [ $((10#$v)) -gt "$newest" ]; then
        newest=$((10#$v))
        newest_file="$path"
    fi
done < <(git ls-tree -z --name-only "$base" "$migrations/")

# Removed or renamed: --no-renames reports a rename as a delete and an add.
while IFS= read -r -d '' path; do
    fail "$path is on main and this branch removes or renames it; an installed database records its version, so put it back as it was"
done < <(git diff -z --no-renames --name-only --diff-filter=D "$merge_base" HEAD -- "$migrations/")

added=0
stale=""
added_files=""
while IFS= read -r -d '' path; do
    case "$path" in *.sql) ;; *) continue ;; esac
    added=$((added + 1))
    version_of "$path"
    if ! [[ "${path##*/}" =~ ^[0-9]{14}_[a-z0-9]+(_[a-z0-9]+)*\.sql$ ]]; then
        fail "$path is not named <14 digit version>_<lower case name>.sql; create it with scripts/new-migration.sh <name>"
        continue
    fi
    added_files="$added_files $path"
    if [ $((10#$v)) -le "$newest" ]; then
        fail "$path ($v) does not sort after $newest_file ($newest) on $base"
        [ -n "$stale" ] || stale="$v"
    fi
done < <(git diff -z --no-renames --name-only --diff-filter=A "$merge_base" HEAD -- "$migrations/")

if [ -n "$stale" ]; then
    # Every file this branch added from the earliest stale one on, in order, so
    # the renumbered files keep the order they had.
    move=""
    for path in $(printf '%s\n' $added_files | sort); do
        version_of "$path"
        if [ $((10#$v)) -ge $((10#$stale)) ]; then move="$move $path"; fi
    done
    echo "migration-version-check: renumber this branch's files with: scripts/new-migration.sh --renumber$move" >&2
fi

finish
echo "migration-version-check: $added new kernel migration(s), each after $newest"
