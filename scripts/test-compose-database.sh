#!/usr/bin/env bash
# Prove the database roles of docker-compose.yml: a new volume connects the
# kernel as a plain role, a volume from before the split keeps working as it is,
# and the command in UPGRADING.md moves that one to the plain role with
# everything in it. Needs Docker; CI's Cluster job runs it.
#
#   ./scripts/test-compose-database.sh
#   POSTGRES_IMAGE=... POSTGRES_PORT=... ./scripts/test-compose-database.sh
#
# It has a Compose project, a port and volumes of its own and removes them.
set -euo pipefail

cd "$(dirname "$0")/.."
PROJECT="trovato-roles-test-$$"
VOLUME="${PROJECT}_postgres_data"
export POSTGRES_IMAGE="${POSTGRES_IMAGE:-pgvector/pgvector:pg17}"
export POSTGRES_PORT="${POSTGRES_PORT:-25433}"
export POSTGRES_USER=trovato POSTGRES_PASSWORD=trovato POSTGRES_DB=trovato
FAILS=0

compose() { docker compose --env-file /dev/null -p "$PROJECT" -f docker-compose.yml "$@"; }
cleanup() {
    docker rm -f "$PROJECT-old" > /dev/null 2>&1 || true
    compose down -v > /dev/null 2>&1 || true
    docker volume rm "$VOLUME" > /dev/null 2>&1 || true
}
trap cleanup EXIT

# As the kernel connects: over the network, with the password.
as() {
    local user="$1" db="$2"
    shift 2
    docker run --rm --network "${PROJECT}_default" -e PGPASSWORD=trovato --entrypoint psql "$POSTGRES_IMAGE" \
        -h postgres -U "$user" -d "$db" -X -q -At -v ON_ERROR_STOP=1 "$@" 2>&1
}
expect() {
    local label="$1" want="$2" got
    shift 2
    got="$("$@")" || got="ERROR $got"
    if [ "$got" = "$want" ]; then echo "ok   $label"; else echo "FAIL $label: wanted '$want', got '$got'"; FAILS=$((FAILS + 1)); fi
}
refused() {
    local label="$1" reason="$2" got
    shift 2
    if got="$("$@" 2>&1)"; then
        echo "FAIL $label: was allowed"; FAILS=$((FAILS + 1))
    elif [[ "$got" != *"$reason"* ]]; then
        echo "FAIL $label: refused, but not for '$reason': $got"; FAILS=$((FAILS + 1))
    else
        echo "ok   $label"
    fi
}
HEALTH=(compose exec -T postgres bash /docker-entrypoint-initdb.d/healthcheck)
SUPER="SELECT rolsuper FROM pg_roles WHERE rolname = current_user"
LOGIN_SUPER="SELECT rolsuper FROM pg_roles WHERE rolname = session_user"

plain_role() { # plain_role <which volume>
    expect "$1: the role it acts as is no superuser" f as trovato trovato -c "$SUPER"
    expect "$1: the role that logs in is no superuser" f as trovato trovato -c "$LOGIN_SUPER"
    expect "$1: temporary files have a limit" 4GB as trovato trovato -c "SHOW temp_file_limit"
    expect "$1: it makes a database with pgvector in it" vector as trovato trovato \
        -c "CREATE DATABASE made_later" -c '\connect made_later' -c "CREATE TABLE t (v vector(2))" \
        -c "SELECT extname FROM pg_extension WHERE extname = 'vector'"
    expect "$1: and drops it" "" as trovato trovato -c "DROP DATABASE made_later"
    refused "$1: it cannot read the server's files" "permission denied" as trovato trovato -c "SELECT pg_read_file('/etc/passwd')"
    refused "$1: the superuser has no way in over the network" "password authentication failed" as trovato_superuser trovato -c "SELECT 1"
    expect "$1: the superuser gets in inside the container" t \
        compose exec -T postgres psql -U trovato_superuser -d trovato -At -c "$SUPER"
}

echo "== A new volume"
compose up -d --wait postgres
plain_role new
compose down -v > /dev/null 2>&1

echo "== A new volume with a password that is no part of an address"
export POSTGRES_PASSWORD='a/b:c@d#e?f%41 $g"h'
compose up -d --wait postgres
for service in trovato dev; do
    # As the service connects: its own address and password, as Compose gives them,
    # which prints a $ as $$.
    env="$(compose --profile full --profile dev config --format json |
        jq -c ".services.$service.environment | map_values(gsub(\"[$][$]\"; \"$\"))")"
    expect "password: $service connects with it" trovato \
        docker run --rm --network "${PROJECT}_default" -e PGPASSWORD="$(jq -r .PGPASSWORD <<< "$env")" --entrypoint psql "$POSTGRES_IMAGE" \
        "$(jq -r .DATABASE_URL <<< "$env")" -X -At -c "SELECT session_user"
done
compose down -v > /dev/null 2>&1
export POSTGRES_PASSWORD=trovato

echo "== A new volume whose setup fails"
# The app's role cannot be the superuser: the init file stops, the container is
# started again, and the image then skips the init files.
POSTGRES_USER=trovato_superuser compose up -d postgres 2> /dev/null
for _ in $(seq 60); do as trovato_superuser trovato -c "SELECT 1" > /dev/null && break; sleep 1; done
refused "failed setup: the health check says so" "did not finish" \
    "${HEALTH[@]}"
compose down -v > /dev/null 2>&1

echo "== A volume from before"
docker run -d --name "$PROJECT-old" -v "$VOLUME:/var/lib/postgresql/data" \
    -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=trovato "$POSTGRES_IMAGE" > /dev/null
export POSTGRES_PASSWORD=not_the_volumes
for _ in $(seq 60); do docker exec "$PROJECT-old" pg_isready -q -h 127.0.0.1 && break; sleep 1; done
# One of each kind of thing the kernel, a plugin or a test makes.
docker exec -i "$PROJECT-old" psql -U trovato -d trovato -X -q -v ON_ERROR_STOP=1 <<'SQL'
CREATE EXTENSION vector;
CREATE TABLE item (id serial PRIMARY KEY, title text, embedding vector(2), free int GENERATED ALWAYS AS IDENTITY);
INSERT INTO item (title) VALUES ('kept');
CREATE FUNCTION tg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
CREATE TRIGGER tg BEFORE UPDATE ON item FOR EACH ROW EXECUTE FUNCTION tg();
CREATE FUNCTION add(a int, b int DEFAULT 1) RETURNS int LANGUAGE sql AS 'SELECT a + b';
CREATE PROCEDURE nothing() LANGUAGE sql AS 'SELECT 1';
CREATE AGGREGATE total(int) (SFUNC = int4pl, STYPE = int);
CREATE VIEW titles AS SELECT title FROM item;
CREATE MATERIALIZED VIEW kept_titles AS SELECT title FROM item;
CREATE SEQUENCE plain_sequence;
CREATE TYPE mood AS ENUM ('good');
CREATE TYPE pair AS (a int, b int);
CREATE DOMAIN positive AS int CHECK (VALUE > 0);
CREATE COLLATION by_number (provider = icu, locale = 'und-u-kn-true');
CREATE STATISTICS item_statistics ON id, title FROM item;
CREATE TEXT SEARCH CONFIGURATION words (COPY = simple);
CREATE SCHEMA "Other one";
CREATE TABLE "Other one"."Odd ""name" (id int);
CREATE TABLE parts (id int) PARTITION BY RANGE (id);
CREATE TABLE parts_1 PARTITION OF parts FOR VALUES FROM (1) TO (2);
SELECT lo_from_bytea(0, 'x') \g /dev/null
CREATE PUBLICATION changes FOR TABLE item;
CREATE DATABASE "trovato test";
CREATE DATABASE "a=b";
\connect "trovato test"
CREATE TABLE second (id int);
\connect -reuse-previous=on "dbname='a=b'"
CREATE TABLE third (id int);
\connect -reuse-previous=on "dbname='postgres'"
CREATE TABLE fourth (id int);
SQL
docker stop "$PROJECT-old" > /dev/null
docker rm "$PROJECT-old" > /dev/null

compose up -d --wait postgres 2> /dev/null
expect "old: it works with the new file as it is" kept as trovato trovato -c "SELECT title FROM item"
expect "old: it is healthy" "" "${HEALTH[@]}"
expect "old: its role is a superuser still" t as trovato trovato -c "$SUPER"

LEFT="SELECT count(*) || coalesce(string_agg(DISTINCT ' ' || o.oid::regtype, ''), '') FROM (SELECT oid, relowner AS owner FROM pg_class UNION ALL SELECT oid, proowner FROM pg_proc
    UNION ALL SELECT oid, typowner FROM pg_type UNION ALL SELECT oid, nspowner FROM pg_namespace
    UNION ALL SELECT oid, collowner FROM pg_collation UNION ALL SELECT oid, stxowner FROM pg_statistic_ext
    UNION ALL SELECT oid, cfgowner FROM pg_ts_config UNION ALL SELECT oid, lomowner FROM pg_largeobject_metadata) o
    WHERE oid >= 16384 AND pg_get_userbyid(owner) <> 'trovato_owner'
      AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.objid = o.oid AND d.deptype = 'e')
      AND NOT EXISTS (SELECT FROM pg_depend d JOIN pg_type t ON t.oid = d.refobjid JOIN pg_depend e ON e.objid = t.oid AND e.deptype = 'e' WHERE d.objid = o.oid)"
MOVE=(compose exec -T postgres bash)
refused "a move that names no database of the volume changes nothing" "Nothing was changed" \
    compose exec -T -e POSTGRES_DB=nowhere postgres bash < docker/postgres/move-to-plain-role.sh
expect "and the role can still log in" kept as trovato trovato -c "SELECT title FROM item"
for run in first second; do
    echo "== The move, $run run"
    # The password in .env is not the volume's.
    "${MOVE[@]}" < docker/postgres/move-to-plain-role.sh
    plain_role "moved, $run run"
    expect "moved: nothing is left with the superuser" 0 as trovato trovato -c "$LEFT"
    expect "moved: nor in the other database" 0 as trovato "trovato test" -c "$LEFT"
    expect "moved: nor in one whose name has a =" "third|vector" as trovato postgres -c '\connect -reuse-previous=on "dbname='"'a=b'"'"' \
        -c "ALTER TABLE third ALTER COLUMN id SET NOT NULL" -c "SELECT (SELECT relname FROM pg_class WHERE relname = 'third'), extname FROM pg_extension WHERE extname = 'vector'"
    expect "moved: the rows are there, and the schema can change" kept as trovato trovato \
        -c "ALTER TABLE item ALTER COLUMN title SET DEFAULT 'x'" -c "ALTER TABLE \"Other one\".\"Odd \"\"name\" ALTER COLUMN id SET NOT NULL" \
        -c "CREATE OR REPLACE FUNCTION tg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'" \
        -c "REFRESH MATERIALIZED VIEW kept_titles" -c "SELECT title FROM item"
done


echo "== A volume whose database is postgres"
compose down -v > /dev/null 2>&1
docker volume rm "$VOLUME" > /dev/null 2>&1 || true # Compose keeps one it did not make
docker run -d --name "$PROJECT-old" -v "$VOLUME:/var/lib/postgresql/data" \
    -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato "$POSTGRES_IMAGE" > /dev/null
for _ in $(seq 60); do docker exec "$PROJECT-old" pg_isready -q -h 127.0.0.1 && break; sleep 1; done
docker exec "$PROJECT-old" psql -U trovato -d postgres -q -c "CREATE TABLE item (id int)"
docker stop "$PROJECT-old" > /dev/null
docker rm "$PROJECT-old" > /dev/null
export POSTGRES_DB=postgres
compose up -d --wait postgres 2> /dev/null
"${MOVE[@]}" < docker/postgres/move-to-plain-role.sh
expect "moved: its tables are the owner's" trovato_owner as trovato postgres -c "SELECT relowner::regrole FROM pg_class WHERE relname = 'item'"

if [ "$FAILS" -gt 0 ]; then echo "$FAILS failed"; exit 1; fi
echo "All passed."
