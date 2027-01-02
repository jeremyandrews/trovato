# explain.sh <db> <out file>: one fill slice, by hand, rolled back, per type
. /tmp/tp13/lib.sh
db=$1 out=$2
src=$(q $db "SELECT prosrc FROM pg_proc WHERE proname='trovato_item_filter_values'")
{
echo "# $(ts) database $db"
echo "items: $(q $db "SELECT count(*) FROM item"); indexes on item: $(q $db "SELECT count(*) FROM pg_index WHERE indrelid='item'::regclass")"
echo "triggers on item: $(q $db "SELECT string_agg(tgname, ', ' ORDER BY tgname) FROM pg_trigger WHERE tgrelid='item'::regclass AND NOT tgisinternal")"
echo "queue trigger WHEN: $(q $db "SELECT pg_get_triggerdef(oid) FROM pg_trigger WHERE tgname='item_search_index_queue_update'")"
} > "$out"
echo "$src" | grep -o "WHEN '[a-z_0-9]*' THEN .*" | while read -r line; do
  t=$(echo "$line" | sed -E "s/^WHEN '([^']*)' THEN .*/\1/")
  copy=$(echo "$line" | sed -E "s/^WHEN '[^']*' THEN //; s/NEW\.fields/fields/g")
  n=$(q $db "SELECT count(*) FROM item WHERE type='$t'")
  [ "$n" -lt 1000 ] && continue
  for slice in 7f 80; do
    hi=$(printf '%02x' $((16#$slice + 1)))
    sql="UPDATE item SET filter_values = $copy WHERE type = '$t' AND id >= '${slice}000000-0000-0000-0000-000000000000'::uuid AND id < '${hi}000000-0000-0000-0000-000000000000'::uuid AND filter_values IS DISTINCT FROM $copy"
    {
      echo; echo "## type $t ($n items), slice $slice"
      echo "queue rows before: $(q $db "SELECT count(*) FROM search_index_queue")"
      psql -X -qAt "$PGBASE/$db" <<SQL
BEGIN;
SELECT 'wal lsn before: ' || pg_current_wal_lsn();
EXPLAIN (ANALYZE, BUFFERS, WAL, VERBOSE) $sql;
SELECT 'queue rows in the transaction: ' || count(*) FROM search_index_queue;
SELECT 'wal lsn after: ' || pg_current_wal_lsn();
ROLLBACK;
SQL
    } >> "$out" 2>&1
  done
done
