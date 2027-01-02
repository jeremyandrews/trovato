#!/usr/bin/env bash
# shellcheck disable=SC2015 # `A && ok || bad`: ok never fails
# The restore drill, end to end, against a local PostgreSQL 16 and MinIO: a
# real Trovato image writes a site with a public and a private file, a restore
# point is taken, the bucket and the site then change, and restore-drill.sh
# has to bring back the site as it was at that point. It then has to fail on a
# restore that lost a file. Run by CI's Cluster job, which has the image.
#
#   deploy/aws/scripts/test-restore-drill.sh <trovato image>
#
# Needs docker, aws, psql, jq, curl and openssl. No AWS account: every aws
# call goes to the MinIO container, with credentials made for this run.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
IMAGE="${1:-}"
[[ -n "$IMAGE" ]] || { echo "usage: $0 <trovato image>" >&2; exit 2; }
for tool in docker aws psql jq curl openssl; do
    command -v "$tool" >/dev/null 2>&1 || { echo "$tool is needed" >&2; exit 2; }
done
ID="drilltest$$"
WORK="$(mktemp -d)"
# The image's user, not the caller, opens /work/site.ndjson. mktemp made the directory 0700.
chmod 711 "$WORK"
cleanup() {
    docker ps -aq --filter "label=trovato.drilltest=$ID" | xargs docker rm -fv >/dev/null 2>&1 || true
    docker network rm "$ID" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT
FAILS=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }

POSTGRES_IMAGE="${POSTGRES_IMAGE:-pgvector/pgvector:pg16}"
REDIS_IMAGE="${REDIS_IMAGE:-public.ecr.aws/docker/library/redis:7-alpine}"
MINIO_IMAGE="${MINIO_IMAGE:-$(sed -n 's/^IMAGE="\(.*\)"$/\1/p' "$HERE/../../../scripts/ci-start-minio.sh")}"

# ── a site, its database and its bucket ─────────────────────────────────────
docker network create "$ID" >/dev/null
run() { docker run -d --network "$ID" --label "trovato.drilltest=$ID" "$@" >/dev/null; }
AWS_ACCESS_KEY_ID="drill$(openssl rand -hex 8)"
AWS_SECRET_ACCESS_KEY="$(openssl rand -hex 24)"
export AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_DEFAULT_REGION=us-east-1 AWS_EC2_METADATA_DISABLED=true AWS_PAGER=
unset AWS_PROFILE AWS_SESSION_TOKEN
# trovato is this throwaway server's superuser, and only what restores uses it:
# pg_restore of a dump that has pgvector comments on the extension, which only the
# extension's owner may, and restore-site.sh drops the extension with the schema
# and has to create it again, which only a superuser may. The site itself connects
# as the plain role drill_site.
run --name "$ID-pg" --network-alias pg -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=site -p 127.0.0.1::5432 "$POSTGRES_IMAGE"
run --name "$ID-redis" --network-alias redis "$REDIS_IMAGE"
port() { docker port "$ID-$1" "$2/tcp" | head -n 1 | sed 's/.*://'; }
export S3_ENDPOINT_URL
# MinIO only stands in for S3: one that does not start says why, and a new one
# takes its place, twice at most.
for try in 1 2 3; do
    run --name "$ID-minio" --network-alias minio -p 127.0.0.1::9000 --tmpfs /data:mode=1777 \
        -e MINIO_ROOT_USER="$AWS_ACCESS_KEY_ID" -e MINIO_ROOT_PASSWORD="$AWS_SECRET_ACCESS_KEY" "$MINIO_IMAGE" server /data
    S3_ENDPOINT_URL="http://127.0.0.1:$(port minio 9000 || true)"
    for _ in $(seq 60); do curl -fsS -m 5 "$S3_ENDPOINT_URL/minio/health/ready" >/dev/null 2>&1 && break 2; sleep 1; done
    {
        echo "minio did not start (try $try of 3), at $S3_ENDPOINT_URL:"
        docker ps -a --filter "name=$ID-minio" --format '{{.Status}} {{.Ports}}'
        curl -sS -m 5 -i "$S3_ENDPOINT_URL/minio/health/ready" 2>&1 || true
        docker logs "$ID-minio" 2>&1 | tail -n 30
    } >&2
    docker rm -fv "$ID-minio" >/dev/null
    [[ "$try" != 3 ]] || exit 1
done
# Every aws call of this run goes to that MinIO, whoever makes it.
export AWS_ENDPOINT_URL="$S3_ENDPOINT_URL"
SITE_DB="postgres://trovato:trovato@127.0.0.1:$(port pg 5432)/site"
wait_for() { # wait_for <what> <command...>
    local what="$1"; shift
    for _ in $(seq 120); do "$@" >/dev/null 2>&1 && return 0; sleep 1; done
    echo "$what did not start" >&2; exit 1
}
wait_for postgres psql "$SITE_DB" -c 'SELECT 1'
APP_ROLE=drill_site APP_PASSWORD=drill_site psql -Xq "$SITE_DB" -f "$HERE/../../../docker/postgres/init/10-roles.sql"
DATABASE_URL="${SITE_DB/trovato:trovato@/drill_site:drill_site@}" "$HERE/../../../scripts/ci-database-role.sh" --check
s3() { aws s3api --endpoint-url "$S3_ENDPOINT_URL" "$@"; }
s3 create-bucket --bucket site-files >/dev/null
s3 put-bucket-versioning --bucket site-files --versioning-configuration Status=Enabled
put() { printf '%s' "$2" >"$WORK/body"; s3 put-object --bucket site-files --key "files/$1" --body "$WORK/body" >/dev/null; }
put 2026/01/public.txt "public as it was"
put 2026/01/private.txt "private as it was"

site_env=(-e DATABASE_URL="postgres://drill_site:drill_site@pg:5432/site" -e REDIS_URL=redis://redis:6379 -e JWT_SECRET="$(openssl rand -hex 32)"
    -e FILE_STORAGE=s3 -e S3_BUCKET=site-files -e S3_REGION=us-east-1 -e S3_PREFIX=files -e S3_ENDPOINT=http://minio:9000 -e S3_ALLOW_HTTP=true
    -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY -e RUST_LOG=warn)
trovato() { docker run --rm -i --network "$ID" --label "trovato.drilltest=$ID" "${site_env[@]}" -v "$WORK:/work:ro" "$IMAGE" ./trovato "$@"; }
trovato migrate >"$WORK/log" 2>&1 || { cat "$WORK/log" >&2; exit 1; }
openssl rand -hex 16 | trovato install --admin-user owner --admin-mail owner@example.com --admin-password-stdin --site-name Drill --site-mail site@example.com >"$WORK/log" 2>&1 ||
    { cat "$WORK/log" >&2; exit 1; }
u=0193a5a0-0000-7000-8000-000000000003
pub=0193a5a0-0000-7000-8000-00000000f001
priv=0193a5a0-0000-7000-8000-00000000f002
d='"created":"2026-01-02T10:00:00Z"'
cat >"$WORK/site.ndjson" <<JSON
{"type":"user","id":"$u","name":"writer",$d}
{"type":"file","id":"$pub","owner_id":"$u","path":"2026/01/public.txt","filename":"public.txt","mime_type":"text/plain",$d}
{"type":"file","id":"$priv","owner_id":"$u","path":"2026/01/private.txt","filename":"private.txt","mime_type":"text/plain",$d}
{"type":"item","id":"0193a5a0-0000-7000-8000-00000000a001","item_type":"page","title":"Public page","author_id":"$u",$d,"changed":"2026-01-02T10:00:00Z","fields":{"field_body":{"value":"<p><a href=\"/files/2026/01/public.txt\">file</a></p>","format":"filtered_html"}}}
{"type":"item","id":"0193a5a0-0000-7000-8000-00000000a002","item_type":"page","title":"Private page","status":0,"author_id":"$u",$d,"changed":"2026-01-02T10:00:00Z","fields":{"field_body":{"value":"<p><a href=\"/files/2026/01/private.txt\">file</a></p>","format":"filtered_html"}}}
JSON
chmod a+r "$WORK/site.ndjson"
trovato import --in-process /work/site.ndjson >"$WORK/log" 2>&1 || { cat "$WORK/log" >&2; exit 1; }
# Work a copy must never do: a mail and a job waiting to go out.
psql -q "$SITE_DB" -v ON_ERROR_STOP=1 >/dev/null <<'SQL'
INSERT INTO mail_outbox (tenant_id, kind, category, recipient, subject)
SELECT id, 'transactional', 'test', 'someone@example.com', 'must not be sent twice' FROM tenant LIMIT 1;
INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) VALUES ('trovato_webhooks', 'deliver', '{}', 0);
-- More new accounts than the drill looks at pages: each has a profile, a published
-- item newer than the public page and closed to an anonymous reader.
INSERT INTO users (id, name, pass, mail, status, created)
SELECT gen_random_uuid(), 'new_' || n, '', 'new_' || n || '@example.com', 1, now() FROM generate_series(1, 60) n;
SELECT create_profiles(array_agg(id)) FROM users WHERE name LIKE 'new\_%';
SQL
# A webhook that announces new users: the drill's own administrator is one.
trovato plugin enable trovato_webhooks >"$WORK/log" 2>&1 || { cat "$WORK/log" >&2; exit 1; }
psql -q "$SITE_DB" -v ON_ERROR_STOP=1 -c "INSERT INTO webhook (name, url, events) VALUES ('someone', 'https://hooks.example.com/x', '[\"user.insert\"]')"
# An object no row names, there already at the restore point (an upload whose
# row never came), with and without a derivative; a derivative of a real one.
put 2026/01/orphan.txt "no row names this"
put styles/thumb/2026/01/orphan.txt "nor this"
put styles/thumb/2026/01/public.txt "a derivative"

# ── the restore point, then what changed after it ───────────────────────────
docker exec "$ID-pg" pg_dump -U trovato -Fc site >"$WORK/site.dump"
sleep 2
AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
sleep 2
put 2026/01/public.txt "overwritten since"
s3 delete-object --bucket site-files --key files/2026/01/private.txt >/dev/null
put 2026/02/later.txt "uploaded since"
versions() { s3 list-object-versions --bucket site-files --output json | jq -S '[(.Versions, .DeleteMarkers)[]? | [.Key, .VersionId, .IsLatest]] | sort'; }
versions >"$WORK/before"

drill() { # drill <dump> <output>
    "$HERE/restore-drill.sh" --local --dump "$1" --at "$AT" --image "$IMAGE" --network "$ID" \
        --source-bucket site-files --postgres-image "$POSTGRES_IMAGE" --redis-image "$REDIS_IMAGE" \
        --s3-endpoint "$S3_ENDPOINT_URL" --site-s3-endpoint http://minio:9000 >"$2" 2>&1
}

# ── the drill ───────────────────────────────────────────────────────────────
if drill "$WORK/site.dump" "$WORK/out"; then ok "the drill passes on a good restore point"; else bad "the drill failed on a good restore point"; fi
sed 's/^/     /' "$WORK/out"
says() { if grep -qE -- "$2" "$WORK/out"; then ok "$1"; else bad "$1: nothing matches '$2'"; fi; }
says "it prints the measured restore time" '^restored in [0-9]+ s \(target 3600 s\)$'
says "both files come back" '^files: 3 restored, 2 left out because no row names them, 0 missing$'
says "the readiness check passed" '^ok +/health/ready$'
says "the schema is current" '^ok +trovato migrate --status'
says "a public page is served" '^ok +public page /item/0193a5a0-0000-7000-8000-00000000a001$'
says "a private file is refused to an anonymous reader" '^ok +private file /files/2026/01/private.txt refused to an anonymous reader$'
says "and served to an administrator, byte for byte" '^ok +private file served to an administrator, as stored$'
says "so is a file of the drill's own" "^ok +the drill's own file /files/drill/drill-[0-9a-f]+.txt refused to an anonymous reader\$"
says "and it is served to an administrator" "^ok +the drill's own file served to an administrator, as stored\$"
says "no waiting mail or job was left in the copy" '^ok +nothing waits to be sent from the copy$'
says "no stored file is without a row" '^ok +every stored file has a row$'
versions >"$WORK/after"
cmp -s "$WORK/before" "$WORK/after" && ok "the site's own bucket is untouched" || bad "the drill changed the site's bucket"
[[ "$(psql -XAtq "$SITE_DB" -c "SELECT count(*) FROM mail_outbox WHERE status = 'queued'")" == 1 ]] && ok "the site's own mail still waits" || bad "the drill touched the site's database"
gone() {
    [[ -z "$(docker ps -aq --filter "label=trovato.restore-drill")" ]] && [[ "$(s3 list-buckets --query 'length(Buckets)' --output text)" == 1 ]]
}
gone && ok "the drill deleted everything it made" || bad "the drill left something behind"

# As in the cluster, where the copy runs with the ConfigMap of a hosted network
# served over https://, and is asked by its host name.
if SITE_URL=https://drill.example.com SMOKE_HOST=drill.example.com TENANT_RESOLUTION_METHOD=host NETWORK_HOST=drill.example.com BASE_DOMAIN=drill.example.com \
    drill "$WORK/site.dump" "$WORK/out"; then ok "the drill passes for a hosted network on https"; else bad "the drill failed for a hosted network on https"; sed 's/^/     /' "$WORK/out"; fi
says "its administrator signs in and gets the private file" '^ok +private file served to an administrator, as stored$'
gone && ok "and it deleted everything too" || bad "and it left something behind"
# The drills' image has jq 1.6, which refuses a keyword as a variable's name;
# the jq of a laptop and of CI takes it.
# shellcheck disable=SC2016 # a regular expression, not a variable
if grep -nE 'as \$(__loc__|and|as|catch|def|elif|else|end|foreach|if|import|include|label|or|reduce|then|try)\b' "$HERE"/{restore-drill,restore-files,restore-site,failover-drill}.sh; then
    bad "a jq variable above is named after a keyword"
else
    ok "no jq variable is named after a keyword"
fi

# ── the site's own bucket, in place (the runbook's way) ─────────────────────
restore() { DATABASE_URL="$SITE_DB" "$HERE/restore-files.sh" --from site-files --at "$AT" --in-place "$@" >"$WORK/out" 2>&1; }
versions >"$WORK/before"
restore --dry-run && ok "restore-files.sh says what it would do in place" || bad "the in place dry run failed"
says "with the file that changed" "^would copy back: files/2026/01/public.txt$"
says "and the one uploaded since" "^would delete: files/2026/02/later.txt$"
: >"$WORK/none"
if restore --names "$WORK/none"; then bad "an empty list of names emptied the bucket"; else ok "an empty list of names is refused"; fi
versions >"$WORK/after"
cmp -s "$WORK/before" "$WORK/after" && ok "and neither changes anything" || bad "the dry run or the refusal changed the bucket"
restore && ok "in place, the files come back" || { bad "the in place restore failed"; cat "$WORK/out"; }
holds() { s3 get-object --bucket site-files --key "files/$1" "$WORK/body" >/dev/null 2>&1 && cat "$WORK/body"; }
[[ "$(holds 2026/01/public.txt)" == "public as it was" && "$(holds 2026/01/private.txt)" == "private as it was" ]] && ok "as they were" || bad "a file is not as it was"
holds 2026/02/later.txt >/dev/null && bad "a file uploaded since is still served" || ok "and the file uploaded since is gone"
[[ "$(s3 list-object-versions --bucket site-files --prefix files/2026/02/later.txt --query 'length(Versions)')" == 1 ]] && ok "but its version is kept" || bad "a version was destroyed"

# ── the site's own database, in place (the runbook's way) ───────────────────
# A copy of the site as it was at the restore point, beside it; since then a
# migration went wrong, an item changed and an account was erased. Run in the
# database's container: its pg_dump is the version the drills' image has.
docker exec "$ID-pg" createdb -U trovato copy
docker exec -i "$ID-pg" pg_restore -U trovato -d copy --exit-on-error <"$WORK/site.dump"
# The backup is of a release whose ledger did not yet name an account's site.
docker exec "$ID-pg" psql -U trovato -d copy -qc "ALTER TABLE erased_account DROP COLUMN IF EXISTS tenant_id"
site_sql() { psql -XAtq "$SITE_DB" -v ON_ERROR_STOP=1 "$@"; }
site_sql -c "CREATE TABLE went_wrong (id int)" -c "UPDATE item SET title = 'spoiled' WHERE kind NOT IN (4, 6)" -c "INSERT INTO erased_account (user_id, tenant_id) VALUES (gen_random_uuid(), gen_random_uuid())"
back() {
    docker exec -i -e PGUSER=trovato -e PGPASSWORD=trovato -e LIVE_HOST=127.0.0.1 -e COPY_HOST=127.0.0.1 -e DB_NAME=site -e COPY_DB=copy -e SITE=site -e WANT_SITE="${WANT_SITE:-site}" \
        "$ID-pg" bash -s -- "$@" <"$HERE/restore-site.sh" >"$WORK/out" 2>&1
}
# The four items are the two pages and the media items of the two files they use:
# the tiles of the standard menus and the profiles of the accounts are items too,
# and are left as they are.
state() { site_sql -c "SELECT (SELECT count(*) FROM item WHERE title = 'spoiled'), to_regclass('went_wrong') IS NOT NULL, (SELECT count(*) FROM erased_account), (SELECT count(*) FROM mail_outbox WHERE status = 'queued')"; }
if back replace "then"; then bad "restore-site.sh replaced data with no dump"; else ok "restore-site.sh changes nothing without a dump"; fi
back dump && ok "it dumps the copy and the site" || { bad "the dump failed"; cat "$WORK/out"; }
if WANT_SITE=other back replace "then"; then bad "it replaced another site's data than the one named"; else ok "it refuses another site than the one it can log in to"; fi
says "and says which it works on" 'this pod works on site, not other'
[[ "$(state)" == "4|t|1|1" ]] && ok "and touched nothing" || bad "the refused replace changed something ($(state))"
docker exec -d "$ID-pg" psql -U trovato -d site -c "SELECT pg_sleep(600)"
busy() { [[ "$(site_sql -c "SELECT count(*) FROM pg_stat_activity WHERE query LIKE 'SELECT pg_sleep%'")" == 1 ]]; }
wait_for "a connection to the site" busy
if back replace "then"; then bad "it replaced data under a connected site"; else ok "it refuses while the site is connected"; fi
says "and says what to do" "stop the site first \(nothing was changed\)$"
[[ "$(state)" == "4|t|1|1" ]] && ok "and nothing changed" || bad "the refused replace changed something ($(state))"
site_sql -c "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE query LIKE 'SELECT pg_sleep%'" >/dev/null
idle() { [[ "$(site_sql -c "SELECT count(*) FROM pg_stat_activity WHERE datname = 'site' AND usename IS NOT NULL")" == 1 ]]; }
wait_for "the site's database to be idle" idle
back replace "then" && ok "the site gets the copy's data" || { bad "the replace failed"; cat "$WORK/out"; }
[[ "$(state)" == "0|f|1|0" ]] && ok "the damage is gone, the erased account stays listed, no old mail waits" || bad "the site is not as it was ($(state))"
back names && [[ "$(sort "$WORK/out" | tr '\n' ' ')" == "2026/01/private.txt 2026/01/public.txt " ]] && ok "it names the site's files" || bad "it names other files: $(cat "$WORK/out")"
back replace now && [[ "$(state)" == "4|t|1|1" ]] && ok "and the site as it was before can be put back" || bad "the way back failed ($(state)): $(cat "$WORK/out")"

# ── restores that must fail ─────────────────────────────────────────────────
# Each from a database of its own, beside the site's.
spoiled() { # spoiled <name> <statement>: the site's dump with that done to it
    docker exec "$ID-pg" createdb -U trovato "$1"
    docker exec -i "$ID-pg" pg_restore -U trovato -d "$1" --exit-on-error <"$WORK/site.dump"
    docker exec "$ID-pg" psql -XAtq -U trovato -d "$1" -v ON_ERROR_STOP=1 -c "$2"
    docker exec "$ID-pg" pg_dump -U trovato -Fc "$1" >"$WORK/$1.dump"
}
# A schema behind the image: its newest migration never ran.
spoiled behind "DELETE FROM _sqlx_migrations WHERE version = (SELECT max(version) FROM _sqlx_migrations)"
# Private files open to anyone: here because the row that makes the drill's own
# file private does not last.
spoiled open "CREATE FUNCTION forget() RETURNS trigger LANGUAGE plpgsql AS \$\$ BEGIN DELETE FROM file_managed WHERE id = NEW.id; RETURN NULL; END \$\$; CREATE TRIGGER forget AFTER INSERT ON file_managed FOR EACH ROW EXECUTE FUNCTION forget()"
drill "$WORK/behind.dump" "$WORK/out-behind" & behind=$!
sleep 2 # a drill is named by the second it starts in
drill "$WORK/open.dump" "$WORK/out-open" & open=$!
if wait "$behind"; then bad "a schema behind the image passed"; else ok "a schema behind the image fails"; fi
if wait "$open"; then bad "a private file open to anyone passed"; else ok "a private file open to anyone fails"; fi
cp "$WORK/out-behind" "$WORK/out"
says "and says how far behind" '^ +Pending: 1$'
says "at the schema check" '^FAIL trovato migrate --status'
cp "$WORK/out-open" "$WORK/out"
says "and names the file" "^FAIL the drill's own file /files/drill/.*: an anonymous reader is answered 200\$"
gone && ok "both delete everything too" || bad "a failed drill left something behind"
# A file whose every version is gone: the row names what no longer exists.
s3 list-object-versions --bucket site-files --prefix files/2026/01/private.txt --output json |
    jq -r '(.Versions, .DeleteMarkers)[]? | .VersionId' | while read -r v; do
    s3 delete-object --bucket site-files --key files/2026/01/private.txt --version-id "$v" >/dev/null
done
if drill "$WORK/site.dump" "$WORK/out"; then bad "a restore that lost a file passed"; else ok "a restore that lost a file fails"; fi
says "and names the file" 'missing: files/2026/01/private.txt'
gone && ok "a failed drill deletes everything too" || bad "a failed drill left something behind"
# A dump that is cut short.
head -c 20000 "$WORK/site.dump" >"$WORK/cut.dump"
if drill "$WORK/cut.dump" "$WORK/out"; then bad "a dump cut short passed"; else ok "a dump cut short fails"; fi
gone && ok "and deletes everything" || bad "and left something behind"

echo
if [[ "$FAILS" -ne 0 ]]; then echo "$FAILS check(s) failed"; exit 1; fi
echo "restore drill: all checks passed"
