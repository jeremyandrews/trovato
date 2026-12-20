#!/usr/bin/env bash
#
# Fail a branch whose new kernel migration does not sort after every kernel
# migration on the `main` it merges into, or that removes or renames one
# already there (B623).
#
#   scripts/migration-version-check.sh                  # against origin/main
#   scripts/migration-version-check.sh <base-ref>       # against something else
#
# CI passes the pull request's base SHA, as for scripts/changelog-check.sh.
#
# WHY ORDER, NOT ONLY UNIQUENESS. sqlx applies the kernel's pending migrations
# in version order and, as `run_kernel` in crates/kernel/src/migrate.rs sets it
# up, applies one numbered below an applied one without complaint. So a branch
# whose migration sorts before one that landed on `main` meanwhile still starts,
# but a database that ran `main` applies the two in the opposite order to a
# fresh install. Requiring every new version to sort after the base's newest
# keeps one order everywhere. The fix is the branch's own: renumber the file it
# added with `scripts/new-migration.sh --renumber <file>`, never one on `main`.
#
# Duplicate versions within the tree are the unit test `migration_versions_are_unique` in
# crates/kernel/src/migration_rule.rs, which runs without git.
#
# Bash 3.2 safe.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

migrations="crates/kernel/migrations"

die() {
    echo "migration-version-check: $*" >&2
    exit 1
}

base="${1:-origin/main}"
git rev-parse --verify --quiet "$base^{commit}" > /dev/null ||
    die "cannot resolve base ref '$base'"
merge_base="$(git merge-base "$base" HEAD)" ||
    die "no merge base between '$base' and HEAD"

version_of() {
    local name="${1##*/}"
    echo "${name%%_*}"
}

is_version() {
    printf '%s\n' "$1" | grep -Eq '^[0-9]{14}$'
}

# The newest kernel migration version on the base tip: what the branch lands on.
newest=0
newest_file=""
while IFS= read -r path; do
    case "$path" in *.sql) ;; *) continue ;; esac
    v="$(version_of "$path")"
    is_version "$v" || continue
    if [ $((10#$v)) -gt "$newest" ]; then
        newest=$((10#$v))
        newest_file="$path"
    fi
done < <(git ls-tree --name-only "$base" "$migrations/")

failures=0
fail() {
    echo "migration-version-check: $*" >&2
    failures=$((failures + 1))
}

# Removed or renamed: --no-renames reports a rename as a delete and an add.
while IFS= read -r path; do
    [ -n "$path" ] || continue
    fail "$path is on main and this branch removes or renames it; an installed database records its version, so put it back as it was"
done < <(git diff --no-renames --name-only --diff-filter=D "$merge_base" HEAD -- "$migrations/")

added=0
while IFS= read -r path; do
    [ -n "$path" ] || continue
    case "$path" in *.sql) ;; *) continue ;; esac
    added=$((added + 1))
    v="$(version_of "$path")"
    if ! is_version "$v"; then
        fail "$path does not start with a 14 digit version; create it with scripts/new-migration.sh <name>"
    elif [ $((10#$v)) -le "$newest" ]; then
        fail "$path ($v) does not sort after $newest_file ($newest) on $base; renumber this branch's file with: scripts/new-migration.sh --renumber $path"
    fi
done < <(git diff --no-renames --name-only --diff-filter=A "$merge_base" HEAD -- "$migrations/")

if [ "$failures" -gt 0 ]; then
    echo "migration-version-check: $failures problem(s); see CONTRIBUTING.md, \"Adding a kernel migration\"" >&2
    exit 1
fi
echo "migration-version-check: $added new kernel migration(s), each after $newest"
