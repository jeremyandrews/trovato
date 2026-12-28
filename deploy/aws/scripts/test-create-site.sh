#!/usr/bin/env bash
# Prove deploy/aws/kubernetes/dba/create-site.sql against PostgreSQL 16 the
# way RDS runs it: as a master user that is not a superuser (CREATEDB,
# CREATEROLE). Two sites, a rerun, a rotation to the _b login, and the DDL
# Trovato runs while it serves. Needs Docker; run by scripts/ci-infra-check.sh.
#
#   deploy/aws/scripts/test-create-site.sh
set -euo pipefail

SQL="${CREATE_SITE_SQL:-$(cd "$(dirname "$0")/.." && pwd)/kubernetes/dba/create-site.sql}"
IMAGE="postgres:16-bookworm@sha256:cd0e9518bda5f2ea667ff84d22795d089720c883f288e215d97ce57437e8ef37"
NAME="trovato-create-site-test-$$"
FAILS=0
# shellcheck source=../../../scripts/ci-retry.sh
source "$(cd "$(dirname "$0")/../../.." && pwd)/scripts/ci-retry.sh"

# The image is pulled with the retry first, so the test itself runs once.
retry "docker pull postgres" docker pull -q "$IMAGE" >/dev/null
# Password authentication on every connection, as RDS: the image's default
# trusts 127.0.0.1, which would let a wrong password in.
docker run -d --rm --name "$NAME" -e POSTGRES_PASSWORD=super \
    -e POSTGRES_INITDB_ARGS="--auth-host=scram-sha-256 --auth-local=scram-sha-256" "$IMAGE" >/dev/null
trap 'docker rm -f "$NAME" >/dev/null 2>&1 || true' EXIT
for _ in $(seq 60); do docker exec "$NAME" pg_isready -q -h 127.0.0.1 2>/dev/null && break; sleep 1; done
docker cp "$SQL" "$NAME:/create-site.sql" >/dev/null

# psql as a user (password = user name), in a database; extra args follow.
as() {
    local user="$1" db="$2"
    shift 2
    docker exec -e PGPASSWORD="$user" "$NAME" psql -h 127.0.0.1 -U "$user" -d "$db" -X -q -v ON_ERROR_STOP=1 -At "$@"
}
# psql as the master, with the passwords in the environment as the Job has
# them: owner password, app password; extra args follow.
master_sql() {
    local owner_pw="$1" app_pw="$2"
    shift 2
    docker exec -e PGPASSWORD=master -e OWNER_PASSWORD="$owner_pw" -e APP_PASSWORD="$app_pw" "$NAME" psql -h 127.0.0.1 -U master -d postgres -X -q -v ON_ERROR_STOP=1 -At "$@"
}
# A site as the master: db, owner, app.
site() {
    master_sql "$2" "$3" -v db="$1" -v owner="$2" -v app="$3" -f /create-site.sql >/dev/null
}
expect() {
    local label="$1" want="$2"
    shift 2
    local got
    got="$("$@" 2>&1)" || got="ERROR"
    if [[ "$got" == *"$want"* ]]; then echo "ok   $label"; else echo "FAIL $label: wanted '$want', got '$got'"; FAILS=$((FAILS + 1)); fi
}
succeeds() {
    local label="$1"
    shift
    local out
    if out="$("$@" 2>&1)"; then echo "ok   $label"; else echo "FAIL $label: $out"; FAILS=$((FAILS + 1)); fi
}
# refused <label> <reason> <command...>: the command fails, for that reason.
refused() {
    local label="$1" reason="$2" out
    shift 2
    if out="$("$@" 2>&1)"; then
        echo "FAIL $label: was allowed"; FAILS=$((FAILS + 1))
    elif [[ "$out" != *"$reason"* ]]; then
        echo "FAIL $label: refused, but not for '$reason': $out"; FAILS=$((FAILS + 1))
    else
        echo "ok   $label"
    fi
}

docker exec -e PGPASSWORD=super "$NAME" psql -h 127.0.0.1 -U postgres -X -q \
    -c "CREATE ROLE master LOGIN CREATEDB CREATEROLE PASSWORD 'master'" >/dev/null

site site_a site_a_owner site_a_app_a
site site_a site_a_owner site_a_app_a
echo "ok   the script runs twice for one site"
site site_b site_b_owner site_b_app_a

expect "the app acts as the owner" "site_a_owner" as site_a_app_a site_a -c "SELECT current_user"
succeeds "the app creates a table" as site_a_app_a site_a -c "CREATE TABLE item (id int PRIMARY KEY, v text)"
expect "the owner owns what the app creates" "site_a_owner" as site_a_app_a site_a -c "SELECT tableowner FROM pg_tables WHERE tablename = 'item'"
succeeds "the owner creates a table, as migrate does" as site_a_owner site_a -c "CREATE TABLE made_by_migrate (id int)"
expect "the app writes rows" "1" as site_a_app_a site_a -c "INSERT INTO made_by_migrate VALUES (1); SELECT count(*) FROM made_by_migrate"
# What gather/field_sql.rs and field_index.rs run while serving (CONCURRENTLY
# cannot run in a transaction, so one statement per psql call).
succeeds "the app indexes a migrated table concurrently" as site_a_app_a site_a -c "CREATE INDEX CONCURRENTLY made_by_migrate_id ON made_by_migrate (id) WHERE id > 0"
succeeds "the app replaces a trigger function" as site_a_app_a site_a -c "CREATE OR REPLACE FUNCTION trovato_item_filter_values() RETURNS trigger LANGUAGE plpgsql AS \$\$BEGIN RETURN NEW; END\$\$"
succeeds "the app adds statistics" as site_a_app_a site_a -c "CREATE STATISTICS IF NOT EXISTS s ON id, v FROM item"
succeeds "the app analyzes a migrated table" as site_a_app_a site_a -c "ANALYZE made_by_migrate"
expect "the index the app built is there and valid" "t" as site_a_app_a site_a -c "SELECT indisvalid FROM pg_index WHERE indexrelid = 'made_by_migrate_id'::regclass"

# RDS gives the master no way to set temp_file_limit on a role: the script says
# so and finishes. A master that may set it does.
expect "a master that may not set temp_file_limit says so" "temp_file_limit was not set on the app role" \
    master_sql site_a_owner site_a_app_a -v db=site_a -v owner=site_a_owner -v app=site_a_app_a -f /create-site.sql
expect "and leaves the server's own" "-1" as site_a_app_a site_a -c "SHOW temp_file_limit"
docker exec -e PGPASSWORD=super "$NAME" psql -h 127.0.0.1 -U postgres -X -q \
    -c "GRANT SET ON PARAMETER temp_file_limit TO master" >/dev/null
site site_a site_a_owner site_a_app_a
expect "a master that may sets it on the app" "4GB" as site_a_app_a site_a -c "SHOW temp_file_limit"

# Rotation: the _b login takes over everything _a made.
site site_a site_a_owner site_a_app_b
succeeds "_b alters a table _a created" as site_a_app_b site_a -c "ALTER TABLE item ADD COLUMN w text"
succeeds "_b drops an index _a created" as site_a_app_b site_a -c "DROP INDEX CONCURRENTLY IF EXISTS made_by_migrate_id"
succeeds "_b replaces a function _a created" as site_a_app_b site_a -c "CREATE OR REPLACE FUNCTION trovato_item_filter_values() RETURNS trigger LANGUAGE plpgsql AS \$\$BEGIN RETURN NULL; END\$\$"
succeeds "_b drops statistics _a created" as site_a_app_b site_a -c "DROP STATISTICS IF EXISTS s"
expect "the index _b dropped is gone" "0" as site_a_app_b site_a -c "SELECT count(*) FROM pg_indexes WHERE indexname = 'made_by_migrate_id'"

# Passwords (each login's is its name, set by the script).
expect "_b logs in with its own password" "1" as site_a_app_b site_a -c "SELECT 1"
expect "_a still logs in with its own" "1" as site_a_app_a site_a -c "SELECT 1"
refused "a wrong password is refused" "password authentication failed" docker exec -e PGPASSWORD=wrong "$NAME" psql -h 127.0.0.1 -U site_a_app_a -d site_a -X -At -c "SELECT 1"
# A rerun sets the password it is given (a rotation re-runs it for a login).
site site_c site_c_owner site_c_app_a
master_sql site_c_owner changed -v db=site_c -v owner=site_c_owner -v app=site_c_app_a -f /create-site.sql >/dev/null
expect "a rerun sets the new password" "1" docker exec -e PGPASSWORD=changed "$NAME" psql -h 127.0.0.1 -U site_c_app_a -d site_c -X -At -c "SELECT 1"
refused "and the old one no longer works" "password authentication failed" as site_c_app_a site_c -c "SELECT 1"
refused "a missing password stops the script" "OWNER_PASSWORD and APP_PASSWORD must be set" master_sql site_d_owner "" -v db=site_d -v owner=site_d_owner -v app=site_d_app_a -f /create-site.sql
as master postgres -c "CREATE DATABASE not_a_site" >/dev/null
refused "a database the site does not own is refused" "that database exists and is not this site's" master_sql site_e_owner site_e_app_a -v db=not_a_site -v owner=site_e_owner -v app=site_e_app_a -f /create-site.sql
expect "and its privileges are untouched" "t" as master postgres -c "SELECT datacl IS NULL FROM pg_database WHERE datname = 'not_a_site'"
expect "and it creates no role" "0" as master postgres -c "SELECT count(*) FROM pg_roles WHERE rolname LIKE 'site_d%'"

refused "a site's app cannot connect to another site's database" "permission denied for database" as site_b_app_a site_a -c "SELECT 1"
refused "a site's owner cannot connect to another site's database" "permission denied for database" as site_b_owner site_a -c "SELECT 1"
# As the login itself too (SET ROLE NONE drops the owner it acts as).
refused "the app cannot create a database" "permission denied to create database" as site_a_app_a site_a -c "CREATE DATABASE other"
refused "the app cannot create a role" "permission denied to create role" as site_a_app_a site_a -c "CREATE ROLE other"
refused "the app's own login cannot create a database" "permission denied to create database" as site_a_app_a site_a -c "SET ROLE NONE" -c "CREATE DATABASE other"
refused "the app's own login cannot create a role" "permission denied to create role" as site_a_app_a site_a -c "SET ROLE NONE" -c "CREATE ROLE other"
refused "the owner cannot create a database" "permission denied to create database" as site_a_owner site_a -c "CREATE DATABASE other"

echo
if [[ "$FAILS" -ne 0 ]]; then
    echo "$FAILS check(s) failed"
    exit 1
fi
echo "create-site.sql: all checks passed"
