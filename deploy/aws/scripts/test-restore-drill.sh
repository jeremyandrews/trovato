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
run --name "$ID-pg" --network-alias pg -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=site -p 127.0.0.1::5432 "$POSTGRES_IMAGE"
run --name "$ID-redis" --network-alias redis "$REDIS_IMAGE"
run --name "$ID-minio" --network-alias minio -p 127.0.0.1::9000 --tmpfs /data:mode=1777 \
    -e MINIO_ROOT_USER="$AWS_ACCESS_KEY_ID" -e MINIO_ROOT_PASSWORD="$AWS_SECRET_ACCESS_KEY" "$MINIO_IMAGE" server /data
port() { docker port "$ID-$1" "$2/tcp" | head -n 1 | sed 's/.*://'; }
export S3_ENDPOINT_URL
S3_ENDPOINT_URL="http://127.0.0.1:$(port minio 9000)"
# Every aws call of this run goes to that MinIO, whoever makes it.
export AWS_ENDPOINT_URL="$S3_ENDPOINT_URL"
SITE_DB="postgres://trovato:trovato@127.0.0.1:$(port pg 5432)/site"
wait_for() { # wait_for <what> <command...>
    local what="$1"; shift
    for _ in $(seq 120); do "$@" >/dev/null 2>&1 && return 0; sleep 1; done
    echo "$what did not start" >&2; exit 1
}
wait_for minio curl -fsS "$S3_ENDPOINT_URL/minio/health/ready"
wait_for postgres psql "$SITE_DB" -c 'SELECT 1'
s3() { aws s3api --endpoint-url "$S3_ENDPOINT_URL" "$@"; }
s3 create-bucket --bucket site-files >/dev/null
s3 put-bucket-versioning --bucket site-files --versioning-configuration Status=Enabled
put() { printf '%s' "$2" >"$WORK/body"; s3 put-object --bucket site-files --key "files/$1" --body "$WORK/body" >/dev/null; }
put 2026/01/public.txt "public as it was"
put 2026/01/private.txt "private as it was"

site_env=(-e DATABASE_URL="postgres://trovato:trovato@pg:5432/site" -e REDIS_URL=redis://redis:6379 -e JWT_SECRET="$(openssl rand -hex 32)"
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
trovato import --in-process /work/site.ndjson >"$WORK/log" 2>&1 || { cat "$WORK/log" >&2; exit 1; }
# Work a copy must never do: a mail and a job waiting to go out.
psql -q "$SITE_DB" -v ON_ERROR_STOP=1 >/dev/null <<'SQL'
INSERT INTO mail_outbox (tenant_id, kind, category, recipient, subject)
SELECT id, 'transactional', 'test', 'someone@example.com', 'must not be sent twice' FROM tenant LIMIT 1;
INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) VALUES ('trovato_webhooks', 'deliver', '{}', 0);
SQL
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
says "no waiting mail or job was left in the copy" '^ok +nothing waits to be sent from the copy$'
says "no stored file is without a row" '^ok +every stored file has a row$'
versions >"$WORK/after"
cmp -s "$WORK/before" "$WORK/after" && ok "the site's own bucket is untouched" || bad "the drill changed the site's bucket"
[[ "$(psql -XAtq "$SITE_DB" -c "SELECT count(*) FROM mail_outbox WHERE status = 'queued'")" == 1 ]] && ok "the site's own mail still waits" || bad "the drill touched the site's database"
gone() {
    [[ -z "$(docker ps -aq --filter "label=trovato.restore-drill")" ]] && [[ "$(s3 list-buckets --query 'length(Buckets)' --output text)" == 1 ]]
}
gone && ok "the drill deleted everything it made" || bad "the drill left something behind"

# ── the site's own bucket, in place (the runbook's way) ─────────────────────
restore() { DATABASE_URL="$SITE_DB" "$HERE/restore-files.sh" --from site-files --at "$AT" --in-place "$@" >"$WORK/out" 2>&1; }
versions >"$WORK/before"
restore --dry-run && ok "restore-files.sh says what it would do in place" || bad "the in place dry run failed"
says "with the file that changed" "^would copy back: files/2026/01/public.txt$"
says "and the one uploaded since" "^would delete: files/2026/02/later.txt$"
versions >"$WORK/after"
cmp -s "$WORK/before" "$WORK/after" && ok "and changes nothing" || bad "the dry run changed the bucket"
restore && ok "in place, the files come back" || { bad "the in place restore failed"; cat "$WORK/out"; }
holds() { s3 get-object --bucket site-files --key "files/$1" "$WORK/body" >/dev/null 2>&1 && cat "$WORK/body"; }
[[ "$(holds 2026/01/public.txt)" == "public as it was" && "$(holds 2026/01/private.txt)" == "private as it was" ]] && ok "as they were" || bad "a file is not as it was"
holds 2026/02/later.txt >/dev/null && bad "a file uploaded since is still served" || ok "and the file uploaded since is gone"
[[ "$(s3 list-object-versions --bucket site-files --prefix files/2026/02/later.txt --query 'length(Versions)')" == 1 ]] && ok "but its version is kept" || bad "a version was destroyed"

# ── restores that must fail ─────────────────────────────────────────────────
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
