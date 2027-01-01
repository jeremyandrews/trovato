#!/usr/bin/env bash
# Make the role the tests connect as, as docker-compose.yml does when its volume
# is new (docker/postgres/init), and check that it is no superuser. A service
# container starts before the checkout, so it cannot run those files itself.
#
#   DATABASE_URL=postgres://trovato:trovato@localhost:5432/trovato_test \
#   SUPERUSER_DATABASE_URL=postgres://trovato_superuser:trovato@localhost:5432/trovato_test \
#     ./scripts/ci-database-role.sh
#   DATABASE_URL=... ./scripts/ci-database-role.sh --check   # only the check
#   CI_DATABASE_TUNING=1 ... ./scripts/ci-database-role.sh   # also quicker, below
#
# Only this step gets SUPERUSER_DATABASE_URL. It ends by taking the superuser's
# password away, so no later step can connect as it.
set -euo pipefail

cd "$(dirname "$0")/.."
: "${DATABASE_URL:?DATABASE_URL must be set}"
if ! command -v psql >/dev/null 2>&1; then
    [ -n "${CI:-}" ] || { echo "psql is needed" >&2; exit 2; }
    sudo apt-get install -y -qq postgresql-client
fi

if [ "${1:-}" != "--check" ]; then
    : "${SUPERUSER_DATABASE_URL:?SUPERUSER_DATABASE_URL must be set}"
    # postgres://<role>:<password>@<host>...
    login="${DATABASE_URL#*://}"
    login="${login%%@*}"
    export APP_ROLE="${login%%:*}" APP_PASSWORD="${login#*:}"
    # For a job that runs the integration targets. Its server lives as long as the
    # job, and no test takes its power away: what it writes need not reach the
    # disk, which every commit and every CREATE and DROP DATABASE otherwise waits
    # for. And no just in time compiling: where a neighbour's rows make a table
    # look large it spends 200 ms on a query of 5 ms. Neither changes a plan or an
    # answer (B686). Before the files below, the last of which takes the
    # superuser's password away.
    if [ "${CI_DATABASE_TUNING:-}" = 1 ]; then
        for setting in "fsync = off" "synchronous_commit = off" "full_page_writes = off" "jit = off"; do
            psql "$SUPERUSER_DATABASE_URL" -X -q -v ON_ERROR_STOP=1 -c "ALTER SYSTEM SET $setting"
        done
        psql "$SUPERUSER_DATABASE_URL" -X -q -v ON_ERROR_STOP=1 -c "SELECT pg_reload_conf()" > /dev/null
    fi
    for file in docker/postgres/init/*.sql; do
        psql "$SUPERUSER_DATABASE_URL" -X -q -v ON_ERROR_STOP=1 -f "$file"
    done
fi

app() { psql "$DATABASE_URL" -X -At -v ON_ERROR_STOP=1 -c "$1"; }
# The role it acts as, then the one that logged in, then any role it is or can
# become that is a superuser, could make itself one, or sees or does more than an
# owner (a server role such as pg_execute_server_program). The owner of a database
# is a member of pg_database_owner by itself.
for query in \
    "SELECT rolsuper FROM pg_roles WHERE rolname = current_user" \
    "SELECT rolsuper FROM pg_roles WHERE rolname = session_user" \
    "SELECT count(*) > 0 FROM pg_roles WHERE (rolsuper OR rolcreaterole OR rolreplication OR rolbypassrls OR (rolname ^@ 'pg_' AND rolname <> 'pg_database_owner')) AND pg_has_role(session_user, oid, 'MEMBER')"; do
    answer=$(app "$query")
    echo "$query: $answer"
    if [ "$answer" != f ]; then
        echo "::error::DATABASE_URL connects as a superuser, or as a role that can become one or do more than an owner" >&2
        exit 1
    fi
done
limit=$(app "SHOW temp_file_limit")
echo "$(app "SELECT session_user || ' acts as ' || current_user"), temp_file_limit is $limit"
if [ "$limit" = "-1" ]; then
    echo "::error::the role of DATABASE_URL has no temp_file_limit" >&2
    exit 1
fi
