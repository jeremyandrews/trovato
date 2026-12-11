#!/bin/bash
# The CI query count gate, run once at the 10k scale point for the record.
# Exits with cargo test's status.
WORK=${WORK:-/work}
cd "$WORK/trovato" || exit 1
PGPASSWORD=bench psql -h 127.0.0.1 -U trovato -d postgres -c "CREATE DATABASE trovato_test"
export DATABASE_URL=postgres://trovato:bench@127.0.0.1:5432/trovato_test
export REDIS_URL=redis://127.0.0.1:6379/1
echo "START $(date -u +%FT%TZ)"
cargo test -p trovato-kernel --test performance_test -- --test-threads=1
rc=$?
echo "END $(date -u +%FT%TZ) rc=$rc"
exit $rc
