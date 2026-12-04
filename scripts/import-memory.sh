#!/usr/bin/env bash
#
# Measure the peak memory of `trovato import` as the file grows (B451).
#
#   scripts/import-memory.sh                    # 5,000 and 50,000 records
#   scripts/import-memory.sh 5000 20000 50000   # any sizes
#
# For each size, writes a synthetic import file
# (`crates/kernel/examples/import_fixture.rs`: users, then items each with a
# past revision, five threaded comments, an alias and, for every other item, a
# redirect), then runs the release binary's `trovato import --dry-run` and a
# real `trovato import`, each against a fresh copy of a template database, and
# prints the peak resident memory of the import process alone, as the
# operating system's `time` reports it (`-l` on macOS, `-v` on Linux).
#
# Needs: a release build of `trovato` (`cargo build --release -p
# trovato-kernel --bin trovato`), PostgreSQL client tools on PATH, and
# DATABASE_URL naming an installed site (`trovato migrate`, then
# `trovato install`) with the `page` content type and the `trovato_redirects`
# plugin, which the default plugins give. That database is the template: each
# run copies it (`createdb -T`) and drops the copy afterwards, so it is never
# written. REDIS_URL and the rest of the environment are the site's own.
#
# The numbers this printed when the import's memory was last examined are in
# docs/design/import.md, "Memory".
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"
target="${CARGO_TARGET_DIR:-$root/target}"
binary="$target/release/trovato"
[ -x "$binary" ] || { echo "no release binary at $binary; build it first" >&2; exit 1; }
: "${DATABASE_URL:?DATABASE_URL must name the installed template site}"

sizes=("$@")
[ ${#sizes[@]} -gt 0 ] || sizes=(5000 50000)

case "$(uname)" in
    Darwin) time_flag=-l ;;
    *) time_flag=-v ;;
esac

template="${DATABASE_URL##*/}"
template="${template%%\?*}"
server="${DATABASE_URL%/*}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Peak resident memory in MiB, from either platform's `time` output.
peak_mib() {
    awk '
        /maximum resident set size/ && $1 ~ /^[0-9]+$/ { printf "%.1f", $1 / 1048576; exit }
        /Maximum resident set size/ { printf "%.1f", $NF / 1024; exit }
    ' "$1"
}

printf '%-10s %-8s %12s %10s\n' records mode "peak MiB" seconds
for size in "${sizes[@]}"; do
    file="$work/import-$size.ndjson"
    cargo run -q --release -p trovato-kernel --example import_fixture -- "$size" 1 "$file" >/dev/null
    for mode in dry-run real; do
        copy="import_memory_${size}_${mode//-/_}"
        dropdb --if-exists --maintenance-db="$DATABASE_URL" "$copy" 2>/dev/null
        createdb --maintenance-db="$DATABASE_URL" -T "$template" "$copy"
        args=(import "$file")
        [ "$mode" = dry-run ] && args+=(--dry-run)
        start=$(date +%s)
        if ! DATABASE_URL="$server/$copy" /usr/bin/time "$time_flag" "$binary" "${args[@]}" \
            >"$work/out" 2>"$work/time"; then
            tail -5 "$work/out" "$work/time" >&2
            dropdb --maintenance-db="$DATABASE_URL" "$copy"
            exit 1
        fi
        printf '%-10s %-8s %12s %10s\n' "$size" "$mode" "$(peak_mib "$work/time")" \
            "$(($(date +%s) - start))"
        dropdb --maintenance-db="$DATABASE_URL" "$copy"
    done
done
