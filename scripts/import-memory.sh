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
# written. Each copy is named for the run (its process id) and is dropped
# however the run ends, Ctrl-C included; a name already taken is refused, never
# dropped. Any password in DATABASE_URL reaches the PostgreSQL tools through
# PGPASSWORD (percent encoding is not undone), not their arguments. REDIS_URL
# and the rest of the environment are the site's own: a real import bumps the
# cache generations of any server on that Redis.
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

# IMPORT_MEMORY_TIME names another `time` (scripts/ci-scripts-test.sh uses it).
time_cmd="${IMPORT_MEMORY_TIME:-/usr/bin/time}"
case "$(uname)" in
    Darwin) time_flag=-l ;;
    *) time_flag=-v ;;
esac

# The URL split around its database name, so each copy keeps every other
# connection parameter (host, port, `?sslmode=...`) the template's URL gives.
base="${DATABASE_URL%%\?*}"
query="${DATABASE_URL#"$base"}"
template="${base##*/}"
server="${base%/*}"
# The PostgreSQL tools below get the URL without its password, which goes in
# PGPASSWORD instead: an argument is visible to every user of the machine.
admin_url="$DATABASE_URL"
if [[ $server =~ ^([a-z]+://[^:/@]+):([^@]*)@(.*)$ ]]; then
    admin_url="${BASH_REMATCH[1]}@${BASH_REMATCH[3]}/$template$query"
    export PGPASSWORD="${BASH_REMATCH[2]}"
fi
work="$(mktemp -d)"
# The copy this run is measuring, if any: dropped however the script ends.
copy=""
cleanup() {
    if [ -n "$copy" ]; then
        dropdb --if-exists --maintenance-db="$admin_url" "$copy" || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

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
        # Named for this run (its process id), and never dropped unless this
        # run created it: `createdb` refuses a name that is already taken.
        name="import_memory_$$_${size}_${mode//-/_}"
        createdb --maintenance-db="$admin_url" -T "$template" "$name"
        copy="$name"
        args=(import "$file")
        [ "$mode" = dry-run ] && args+=(--dry-run)
        start=$(date +%s)
        if ! DATABASE_URL="$server/$copy$query" "$time_cmd" "$time_flag" "$binary" "${args[@]}" \
            >"$work/out" 2>"$work/time"; then
            tail -5 "$work/out" "$work/time" >&2
            exit 1
        fi
        printf '%-10s %-8s %12s %10s\n' "$size" "$mode" "$(peak_mib "$work/time")" \
            "$(($(date +%s) - start))"
        dropdb --maintenance-db="$admin_url" "$copy"
        copy=""
    done
done
