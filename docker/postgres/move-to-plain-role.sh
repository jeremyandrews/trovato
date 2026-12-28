#!/usr/bin/env bash
# Move the server of an old Compose volume to the roles a new volume gets
# (docker/postgres/init/10-roles.sql). Before, the kernel's role was the
# server's superuser. Run it inside the container, with every kernel stopped:
#
#   docker compose exec -T postgres bash < docker/postgres/move-to-plain-role.sh
#
# The superuser gets the name trovato_superuser, a plain role gets its old name
# and password, and an owner role gets every database the superuser owned, with
# all that is in it. No row changes. Safe to run again after a failure.
#
# Everything is in one function, so bash has read the whole script before a
# command inside could read the rest of it from standard input.
set -euo pipefail

move() {
    local app="${APP_ROLE:?run this in the container that docker-compose.yml makes}"
    local owner="${app}_owner" super="${POSTGRES_USER:?}" helper=trovato_move_helper
    local db

    # sql <role> <database> [psql arguments]
    sql() { psql -X -q -At -v ON_ERROR_STOP=1 -U "$1" -d "$2" "${@:3}" < /dev/null; }

    # A run that stopped half way may have renamed it already.
    if ! sql "$super" postgres -c "SELECT 1" > /dev/null 2>&1; then
        echo "Renaming the superuser $app to $super"
        # A role cannot rename itself, so a second superuser does it.
        sql "$app" postgres -c "SET client_min_messages = warning" -c "DROP ROLE IF EXISTS $helper" -c "CREATE ROLE $helper LOGIN SUPERUSER"
        psql -X -q -v ON_ERROR_STOP=1 -v app="$app" -v super="$super" -U "$helper" -d postgres \
            <<< 'ALTER ROLE :"app" RENAME TO :"super";'
    fi
    sql "$super" postgres -c "SET client_min_messages = warning" -c "DROP ROLE IF EXISTS $helper"

    echo "Making the roles $app and $owner"
    sql "$super" "${POSTGRES_DB:?}" -f /docker-entrypoint-initdb.d/10-roles.sql

    # The database made last comes last; names may hold anything but a newline.
    sql "$super" postgres -c "SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn AND datname <> 'postgres'
        AND (pg_get_userbyid(datdba) = '$super' OR pg_get_userbyid(datdba) = '$owner') ORDER BY oid" |
    while IFS= read -r db; do
        echo "Giving $owner the database $db"
        psql -X -q -v ON_ERROR_STOP=1 -v owner="$owner" -v db="$db" -U "$super" -d "$db" --single-transaction <<'SQL'
SET LOCAL client_min_messages = warning;
SET trovato.owner = :'owner';
DO $$
DECLARE
  target record;
BEGIN
  -- What the superuser owns here: not the system's, not an extension's, and not
  -- what follows its table (a serial's sequence, an index, a row type).
  FOR target IN
    SELECT DISTINCT CASE i.type WHEN 'statistics object' THEN 'statistics' ELSE i.type END AS type, i.identity
    FROM (SELECT 'pg_namespace'::regclass AS class, oid, nspowner AS owner FROM pg_namespace
          UNION ALL SELECT 'pg_class'::regclass, oid, relowner FROM pg_class WHERE relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
          UNION ALL SELECT 'pg_proc'::regclass, oid, proowner FROM pg_proc
          UNION ALL SELECT 'pg_type'::regclass, t.oid, typowner FROM pg_type t LEFT JOIN pg_class c ON c.oid = typrelid
                    WHERE coalesce(c.relkind, 'c') = 'c'
          UNION ALL SELECT 'pg_collation'::regclass, oid, collowner FROM pg_collation
          UNION ALL SELECT 'pg_conversion'::regclass, oid, conowner FROM pg_conversion
          UNION ALL SELECT 'pg_operator'::regclass, oid, oprowner FROM pg_operator
          UNION ALL SELECT 'pg_opfamily'::regclass, oid, opfowner FROM pg_opfamily
          UNION ALL SELECT 'pg_opclass'::regclass, oid, opcowner FROM pg_opclass
          UNION ALL SELECT 'pg_statistic_ext'::regclass, oid, stxowner FROM pg_statistic_ext
          UNION ALL SELECT 'pg_ts_config'::regclass, oid, cfgowner FROM pg_ts_config
          UNION ALL SELECT 'pg_ts_dict'::regclass, oid, dictowner FROM pg_ts_dict
          UNION ALL SELECT 'pg_largeobject'::regclass, oid, lomowner FROM pg_largeobject_metadata) o
    CROSS JOIN LATERAL pg_identify_object(o.class, o.oid, 0) i
    WHERE o.oid >= 16384 AND o.owner = current_user::regrole
      AND NOT EXISTS (SELECT FROM pg_depend d
                      WHERE d.classid = o.class AND d.objid = o.oid AND d.objsubid = 0
                        AND (d.deptype IN ('e', 'i')
                             OR (d.deptype = 'a' AND EXISTS (SELECT FROM pg_class s WHERE s.oid = o.oid AND s.relkind = 'S'))))
  LOOP
    EXECUTE format('ALTER %s %s OWNER TO %I', target.type, target.identity, current_setting('trovato.owner'));
  END LOOP;
END $$;
ALTER DATABASE :"db" OWNER TO :"owner";
SQL
    done

    sql "$super" postgres -f /docker-entrypoint-initdb.d/90-superuser-local-only.sql
    echo "Done. $app is a superuser: $(sql "$app" "$POSTGRES_DB" -c "SELECT rolsuper FROM pg_roles WHERE rolname = session_user")"
}

move
