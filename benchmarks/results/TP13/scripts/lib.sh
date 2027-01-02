# Helpers for the TP13 rounds. Source it.
PGBASE=postgres://trovato:trovato@localhost:5432
export REDIS_URL=redis://127.0.0.1:6379
OUT=/home/agent/work/repo/benchmarks/results/TP13
export TROVATO_ADMIN_PASSWORD=bench-password-1
LOADTEST=/home/agent/work/repo/target/release/loadtest
ts() { date -u +%Y-%m-%dT%H:%M:%SZ; }
q() { psql -X -qAt "$PGBASE/$1" -c "$2"; }
# Counters: wal lsn, search_index_queue inserts+updates (upserts)
counters() {
  sleep 2
  q "$1" "SELECT pg_current_wal_lsn(), (SELECT COALESCE(n_tup_ins+n_tup_upd,0) FROM pg_stat_user_tables WHERE relname='search_index_queue'), (SELECT count(*) FROM search_index_queue)"
}
serve_bg() {  # serve_bg <build dir> <db> <log>
  ( cd "$1" && DATABASE_URL="$PGBASE/$2" \
    TROVATO_RATE_LIMIT_PAGE=100000000 TROVATO_RATE_LIMIT_STATIC=100000000 \
    TROVATO_RATE_LIMIT_SEARCH=100000000 TROVATO_RATE_LIMIT_LOGIN=100000000 \
    TROVATO_RATE_LIMIT_FORMS=100000000 TROVATO_RATE_LIMIT_API=100000000 \
    PORT=3000 exec target/release/trovato serve ) > "$3" 2>&1 &
  SERVER_PID=$!
}
stop_server() { kill "$SERVER_PID" 2>/dev/null; wait "$SERVER_PID" 2>/dev/null; redis-cli -u "$REDIS_URL" FLUSHALL >/dev/null 2>&1 || true; }
wait_live() {
  until curl -sf http://127.0.0.1:3000/health/live >/dev/null; do
    kill -0 "$SERVER_PID" 2>/dev/null || { echo "server exited" >&2; return 1; }
    sleep 1
  done
}
# Poll item_field_index until every row is ready; log phases. Echo seconds.
wait_ready() {  # wait_ready <db> <log> <start epoch>
  local db=$1 log=$2 start=$3 last=""
  while :; do
    local snap; snap=$(q "$db" "SELECT string_agg(item_type||'/'||field_name||':'||state||':'||COALESCE(phase,'')||':'||COALESCE(progress::text,''), ' ' ORDER BY item_type, field_name) FROM item_field_index WHERE state <> 'ready'")
    local n; n=$(q "$db" "SELECT count(*) FROM item_field_index")
    if [ "$snap" != "$last" ]; then echo "$(ts) +$(( $(date +%s) - start ))s $snap" >> "$log"; last=$snap; fi
    if [ -z "$snap" ] && [ "$n" -gt 0 ]; then echo $(( $(date +%s) - start )); return 0; fi
    kill -0 "$SERVER_PID" 2>/dev/null || { echo "server exited" >&2; return 1; }
    sleep 1
  done
}
editor() {  # editor <label> ; 8 users 120 s
  "$LOADTEST" --host http://127.0.0.1:3000 --scenarios editor --users 8 --increase-rate 8 \
    --run-time 120s --report-file "$OUT/editor-8-$1.md" --report-file "$OUT/editor-8-$1.json" \
    > "$OUT/editor-8-$1.log" 2>&1
}
force_refill() {  # force_refill <db>: what a newly marked field leaves
  q "$1" "UPDATE item SET filter_values = NULL WHERE filter_values IS NOT NULL" >/dev/null
  q "$1" "UPDATE item_field_index SET state='queued', filled=false, started=NULL, finished=NULL, phase=NULL, progress=NULL" >/dev/null
  q "$1" "DELETE FROM search_index_queue" >/dev/null
  q "$1" "VACUUM ANALYZE item" >/dev/null
}
