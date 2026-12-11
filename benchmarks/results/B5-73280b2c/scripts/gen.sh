#!/bin/bash
# B5: generate one scale point. Usage: gen.sh <db> <items>
# Only the three B5 databases; a database that already exists is never
# generated into again. Exits with the generator's status.
set -u
WORK=${WORK:-/work}
db=$1 items=$2
case "$db" in trovato_10k|trovato_1m|trovato_10m) ;; *) echo "gen.sh: unknown database $db" >&2; exit 2 ;; esac
case "$items" in ''|*[!0-9]*) echo "gen.sh: items must be a number" >&2; exit 2 ;; esac
cd "$WORK/trovato" || exit 1
mkdir -p "$WORK/gen"
export PGPASSWORD=bench
psql -v ON_ERROR_STOP=1 -h 127.0.0.1 -U trovato -d postgres -c "CREATE DATABASE $db" ||
  { echo "gen.sh: could not create $db; not generating" >&2; exit 1; }
export DATABASE_URL=postgres://trovato:bench@127.0.0.1:5432/$db
export REDIS_URL=redis://127.0.0.1:6379
start=$(date +%s); echo "START $(date -u +%FT%TZ)"
"$WORK/target/release/trovato" generate --items "$items" --seed 1 --admin-password bench-password-1
rc=$?
end=$(date +%s); echo "END $(date -u +%FT%TZ) rc=$rc wall_seconds=$((end-start))"
psql -h 127.0.0.1 -U trovato -d "$db" -Atc "select 'pg_database_size='||pg_database_size(current_database())||' ('||pg_size_pretty(pg_database_size(current_database()))||')', 'items='||(select count(*) from item), 'comments='||(select count(*) from comment), 'users='||(select count(*) from users)"
exit $rc
