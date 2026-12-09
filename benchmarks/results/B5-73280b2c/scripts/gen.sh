#!/bin/bash
# B5: generate one scale point. Usage: gen.sh <db> <items>
set -u
db=$1 items=$2
cd /work/trovato
mkdir -p /work/gen
export PGPASSWORD=bench
psql -h 127.0.0.1 -U trovato -d postgres -c "CREATE DATABASE $db" 
export DATABASE_URL=postgres://trovato:bench@127.0.0.1:5432/$db
export REDIS_URL=redis://127.0.0.1:6379
start=$(date +%s); echo "START $(date -u +%FT%TZ)"
/work/target/release/trovato generate --items "$items" --seed 1 --admin-password bench-password-1
rc=$?
end=$(date +%s); echo "END $(date -u +%FT%TZ) rc=$rc wall_seconds=$((end-start))"
psql -h 127.0.0.1 -U trovato -d "$db" -Atc "select 'pg_database_size='||pg_database_size('$db')||' ('||pg_size_pretty(pg_database_size('$db'))||')', 'items='||(select count(*) from item), 'comments='||(select count(*) from comment), 'users='||(select count(*) from users)"
