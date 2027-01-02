# gen.sh <build dir> <db> <items>
. /tmp/tp13/lib.sh
psql -X -q "$PGBASE/postgres" -c "DROP DATABASE IF EXISTS $2" -c "CREATE DATABASE $2" || exit 1
cd "$1" && s=$(date +%s) && DATABASE_URL="$PGBASE/$2" target/release/trovato generate --items $3 --seed 1 --admin-password bench-password-1 || exit 1
echo "GENERATE_DONE $2 in $(( $(date +%s) - s ))s; fields: $(q $2 "SELECT count(*) FILTER (WHERE filled) || ' filled of ' || count(*) FROM item_field_index WHERE kind NOT IN ('type','created')"); copies: $(q $2 "SELECT count(*) FILTER (WHERE filter_values IS NOT NULL) || ' of ' || count(*) FROM item")"
