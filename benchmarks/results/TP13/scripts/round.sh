# round.sh <label> <build dir> <seed db>   appends to $OUT/rounds.tsv
set -u
. /tmp/tp13/lib.sh
label=$1 build=$2 seed=$3 db=tp13_run
mkdir -p "$OUT"
log="$OUT/fill-log-$label.txt"; : > "$log"
psql -X -q "$PGBASE/postgres" -c "DROP DATABASE IF EXISTS $db" -c "CREATE DATABASE $db TEMPLATE $seed" || exit 1
items=$(q $db "SELECT count(*) FROM item")
published=$(q $db "SELECT count(*) FROM item WHERE kind=0 AND status=1 AND stage_id='0193a5a0-0000-7000-8000-000000000001'")
echo "$(ts) round $label build=$build seed=$seed items=$items published=$published" >> "$log"
read lsn0 up0 cnt0 <<<"$(counters $db | tr '|' ' ')"
echo "$(ts) fields before serve: $(q $db "SELECT count(*) FILTER (WHERE filled) || ' filled of ' || count(*) FROM item_field_index WHERE kind NOT IN ('type','created')")" >> "$log"
start=$(date +%s); serve_bg "$build" $db "$OUT/server-$label-first.log"
first=$(wait_ready $db "$log" $start) || exit 1
read lsn1 up1 cnt1 <<<"$(counters $db | tr '|' ' ')"
wal1=$(q $db "SELECT pg_wal_lsn_diff('$lsn1','$lsn0')")
echo "$(ts) first serve ready in ${first}s; wal $wal1; queue upserts $((up1-up0))" >> "$log"
sleep 30
editor "$label-idle"
stop_server
force_refill $db
read lsn2 up2 cnt2 <<<"$(counters $db | tr '|' ' ')"
echo "$(ts) forced refill" >> "$log"
start=$(date +%s); serve_bg "$build" $db "$OUT/server-$label-refill.log"
( until [ -n "$(q $db "SELECT 1 FROM item_field_index WHERE phase='filling' LIMIT 1")" ]; do sleep 0.5; done
  echo "$(ts) editor starts (fill running)" >> "$log"; editor "$label-fill"; echo "$(ts) editor ends" >> "$log" ) &
ed=$!
refill=$(wait_ready $db "$log" $start) || exit 1
read lsn3 up3 cnt3 <<<"$(counters $db | tr '|' ' ')"
wal3=$(q $db "SELECT pg_wal_lsn_diff('$lsn3','$lsn2')")
echo "$(ts) refill ready in ${refill}s; wal $wal3; queue upserts $((up3-up2))" >> "$log"
wait $ed
stop_server
printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$label" "$items" "$first" "$wal1" "$((up1-up0))" "$refill" "$wal3" "$((up3-up2))" >> "$OUT/rounds.tsv"
echo "$(ts) done" >> "$log"
