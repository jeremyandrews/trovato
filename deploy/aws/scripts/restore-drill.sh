#!/usr/bin/env bash
# The restore drill (decision 10 (part 3); docs/deployment/restore-runbook.md):
# bring a site back from its backups next to the running one, prove that the
# copy works, say how long it took, and delete it. Nothing of the site itself
# is written.
#
# In the cluster, monthly, as the CronJob restore-drill of the namespace
# trovato-drill (kubernetes/drills/restore.yaml, put there by
# setup-drills.sh, which sets the variables read below). The database is a new
# instance made by point in time recovery, the files come from the bucket's
# versions, and the site runs from the image that serves today:
#
#   restore-drill.sh              # restore, check, delete
#   restore-drill.sh --dry-run    # print every AWS call, make none
#
# Against a local PostgreSQL and MinIO, from a dump (test-restore-drill.sh):
#
#   restore-drill.sh --local --dump <file> --at <time> --image <image> \
#     --network <docker network> --source-bucket <bucket> \
#     --postgres-image <image> --redis-image <image> \
#     --s3-endpoint <url> --site-s3-endpoint <url from a container>
#
# Fails when the copy is not back within the target, a check does not pass, or
# something could not be deleted; in the cluster a failure is also a message on
# the morning topic, never a page.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
die() { echo "error: $*" >&2; exit 1; }
need() { local t; for t in "$@"; do command -v "$t" >/dev/null 2>&1 || die "$t is needed"; done; }

# Recovery point and recovery time (docs/deployment/restore-runbook.md).
RPO_SECS="${RPO_SECS:-300}"
RTO_SECS="${RTO_SECS:-3600}"

mode=aws dry=no
dump="" at="" image="" network="" source_bucket="${SOURCE_BUCKET:-}" pg_image="" redis_image="" s3_endpoint="" site_s3_endpoint=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --local) mode=local; shift ;;
        --dry-run) dry=yes; shift ;;
        --dump) dump="${2:-}"; shift 2 ;;
        --at) at="${2:-}"; shift 2 ;;
        --image) image="${2:-}"; shift 2 ;;
        --network) network="${2:-}"; shift 2 ;;
        --source-bucket) source_bucket="${2:-}"; shift 2 ;;
        --postgres-image) pg_image="${2:-}"; shift 2 ;;
        --redis-image) redis_image="${2:-}"; shift 2 ;;
        --s3-endpoint) s3_endpoint="${2:-}"; shift 2 ;;
        --site-s3-endpoint) site_s3_endpoint="${2:-}"; shift 2 ;;
        *) die "unknown argument $1 (see the top of this script)" ;;
    esac
done
need aws jq curl openssl awk
# The copy is named by libpq's variables: an address the caller has must not win.
unset DATABASE_URL
[[ "$dry" == yes ]] || need psql
# A dry run's calls go to stdout, in their order among the steps.
[[ "$dry" == no ]] || exec 2>&1

ID="drill-$(date -u +%Y%m%d%H%M%S)"
work="$(mktemp -d)"
chmod 700 "$work"
export AWS_PAGER=""
FAILS=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }
# Bash runs a trap only once the command it waits for has ended, and this
# script is stopped by a signal to itself alone (a deleted Job): what may take
# longer than the grace period runs beside it, so that the trap runs at once.
child=""
slow() {
    local rc=0
    if [[ "$dry" == yes && "$1" == aws ]]; then shift; cloud "$@"; return; fi
    "$@" &
    child=$!
    wait "$child" || rc=$?
    child=""
    return "$rc"
}
# In a dry run every AWS call is printed instead of made.
cloud() {
    if [[ "$dry" == yes ]]; then
        printf 'aws' >&2
        printf ' %q' "$@" >&2
        echo >&2
    else
        aws "$@"
    fi
}

# ── where the copy goes ─────────────────────────────────────────────────────
# share is read by the site's container, which runs site.sh from it.
if [[ "$mode" == local ]]; then
    need docker
    for v in dump at image network source_bucket pg_image redis_image s3_endpoint site_s3_endpoint; do
        [[ -n "${!v}" ]] || die "--local needs every option (see the top of this script); $v is empty"
    done
    export AWS_ENDPOINT_URL="$s3_endpoint"
    share="$work/share"
    mkdir "$share"
    target_bucket="$ID"
    site=http://127.0.0.1
    label=trovato.restore-drill
    contain() { docker run -d --network "$network" --label "$label=$ID" "$@" >/dev/null; }
    host_port() { docker port "$1" "$2/tcp" | head -n 1 | sed 's/.*://'; }
else
    for v in AWS_REGION SOURCE_DB SOURCE_BUCKET DRILL_BUCKET DB_SUBNET_GROUP DB_SECURITY_GROUP DB_PARAMETER_GROUP \
        DB_NAME PGUSER PGPASSWORD APP_USER APP_PASSWORD MORNING_TOPIC_ARN; do
        [[ -n "${!v:-}" ]] || die "$v is not set (setup-drills.sh)"
    done
    share="${SHARE:-/drill}"
    target_bucket="$DRILL_BUCKET"
    site=http://127.0.0.1:3000
fi

# ── deleting it, whatever happened ──────────────────────────────────────────
# The instances a restore drill made, by their name and the tag it gives them.
drill_instances() {
    cloud rds describe-db-instances --query "DBInstances[?starts_with(DBInstanceIdentifier, 'drill-') && TagList[?Key=='trovato:drill' && Value=='restore']].[DBInstanceIdentifier,DBInstanceStatus]" --output text
}
drop_instance() { # drop_instance <id>
    local n
    # One that is still being made may refuse for a while.
    for n in 1 2 3 4; do
        cloud rds delete-db-instance --db-instance-identifier "$1" --skip-final-snapshot --delete-automated-backups >/dev/null && break
        [[ "$n" -lt 4 ]] || return 1
        sleep "${RETRY_SECS:-15}"
    done
}
# What an earlier drill left. The Job ends a drill after four hours, so a copy
# named less than that ago may belong to one that is running: then this one does
# not start.
drop_leftovers() {
    local left id status oldest
    oldest="drill-$(date -u -d "@$(($(date +%s) - 14400))" +%Y%m%d%H%M%S)" || return 1
    left="$(drill_instances)" || return 1
    while read -r id status; do
        [[ -n "$id" && "$status" != deleting ]] || continue
        if [[ "$id" > "$oldest" ]]; then
            echo "$id is less than four hours old: another drill may be using it. If none runs, delete it (docs/deployment/restore-runbook.md)" >&2
            return 1
        fi
        drop_instance "$id" || return 1
    done <<<"$left"
}
# This run's own, if it got as far as asking for one.
drop_own() {
    local left
    [[ "$asked" == yes ]] || return 0
    left="$(drill_instances)" || return 1
    if awk -v id="$ID" '$1 == id && $2 != "deleting" { found = 1 } END { exit !found }' <<<"$left"; then drop_instance "$ID"; fi
}
asked=no started_restore=no
empty_bucket() { cloud s3 rm "s3://$target_bucket" --recursive --only-show-errors; }
cleanup() {
    local rc=$? clean=yes
    trap - EXIT TERM INT
    set +e
    [[ -z "$child" ]] || kill "$child" 2>/dev/null
    if [[ "$mode" == local ]]; then
        docker ps -aq --filter "label=$label=$ID" | xargs docker rm -fv >/dev/null 2>&1
        [[ -z "$(docker ps -aq --filter "label=$label=$ID")" ]] || clean=no
        if aws s3api head-bucket --bucket "$target_bucket" >/dev/null 2>&1; then
            aws s3 rb "s3://$target_bucket" --force >/dev/null || clean=no
        fi
    else
        drop_own || clean=no
        # Another drill's files are in it when this one did not start.
        [[ "$started_restore" == no ]] || empty_bucket || clean=no
        if [[ "$dry" == yes ]]; then drop_instance "$ID"; fi
    fi
    rm -rf "$work"
    left_behind=""
    if [[ "$clean" == no ]]; then
        left_behind=" A database it made, drill-*, could not be deleted yet and costs money until you or the next drill delete it."
        echo "FAIL something the drill made is still there: delete it by hand (docs/deployment/restore-runbook.md)"
        [[ "$rc" -ne 0 ]] || rc=1
    fi
    if [[ "$mode" == aws && "$dry" == yes ]]; then
        echo "on a failure, also:" >&2
    fi
    if [[ "$mode" == aws && ("$rc" -ne 0 || "$dry" == yes) ]]; then
        cloud sns publish --topic-arn "$MORNING_TOPIC_ARN" --subject "Trovato: the restore drill failed" \
            --message "The monthly restore drill of ${SITE_NAME:-the site} failed. The site itself is not affected. What failed: kubectl -n trovato-drill logs job/${JOB_NAME:-restore-drill} -c drill.$left_behind What to do: docs/deployment/restore-runbook.md, When the drill fails." >/dev/null ||
            echo "FAIL the morning message was not sent"
    fi
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 143' TERM INT

# ── the site's container ────────────────────────────────────────────────────
# It takes the copy's settings from $share/env, so this one script starts it
# the same way in a pod, where it is a sidecar, and in docker. Restarted by
# Kubernetes it carries on: a step with a result is not run again.
write_env() { # write_env <NAME=value>...
    local kv
    for kv in "$@"; do printf 'export %s=%q\n' "${kv%%=*}" "${kv#*=}"; done >"$share/env.new"
    mv "$share/env.new" "$share/env"
}
wait_file() { # wait_file <file> <seconds> <what>
    local n
    for ((n = 0; n < $2; n++)); do
        [[ -e "$share/$1" ]] && return 0
        sleep 1
    done
    echo "no answer from the site's container after $2 s: $3" >&2
    return 1
}
sql() { psql -XAtq -v ON_ERROR_STOP=1 "$@"; }

started="$(date +%s)"

# ── the database ────────────────────────────────────────────────────────────
if [[ "$mode" == local ]]; then
    echo "== the database, from $(basename "$dump")"
    export PGUSER=trovato PGDATABASE=site PGHOST=127.0.0.1 PGPASSWORD
    PGPASSWORD="$(openssl rand -hex 16)"
    contain --name "$ID-pg" --network-alias "$ID-pg" -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD="$PGPASSWORD" -e POSTGRES_DB=site \
        -p 127.0.0.1::5432 "$pg_image"
    contain --name "$ID-redis" --network-alias "$ID-redis" "$redis_image"
    # Over TCP: the image's first, setup server listens on the socket alone.
    for _ in $(seq 120); do
        docker exec "$ID-pg" pg_isready -h 127.0.0.1 -U trovato -d site >/dev/null 2>&1 && break
        sleep 0.5
    done
    PGPORT="$(host_port "$ID-pg" 5432)"
    export PGPORT
    docker exec -i "$ID-pg" pg_restore -U trovato -d site --no-owner --no-acl --exit-on-error <"$dump" ||
        die "the database could not be restored from the dump"
    database_url="postgres://trovato:$PGPASSWORD@$ID-pg:5432/site"
    redis_url="redis://$ID-redis:6379"
    site_app="$database_url"
else
    echo "== what is there to restore"
    if [[ "$dry" == yes ]]; then drill_instances; else drop_leftovers || die "an instance of an earlier drill is still there"; fi
    started_restore=yes
    empty_bucket || die "the drill's bucket could not be emptied"
    class=db.t4g.small at="${at:-}"
    source="$(cloud rds describe-db-instances --db-instance-identifier "$SOURCE_DB" --query 'DBInstances[0]' --output json)"
    if [[ "$dry" == no ]]; then
        class="$(jq -r .DBInstanceClass <<<"$source")"
        latest="$(jq -r '.LatestRestorableTime[0:19] + "Z"' <<<"$source")"
        at="${at:-$latest}"
        age=$(($(date +%s) - $(date -u -d "$latest" +%s)))
        # RDS ships its log every five minutes, so one late upload is over the
        # target and heals by itself; it is said, and a second one fails.
        if [[ "$age" -le "$RPO_SECS" ]]; then
            ok "recovery point: $age s ago (target $RPO_SECS s)"
        elif [[ "$age" -le "$((RPO_SECS * 2))" ]]; then
            echo "note recovery point: $age s ago, OVER the target of $RPO_SECS s by less than one log upload; the drill fails from $((RPO_SECS * 2)) s"
        else
            bad "recovery point: $age s ago (target $RPO_SECS s)"
        fi
    else
        at="${at:-2026-01-01T00:00:00Z}"
    fi
    echo "== the database, as it was at $at, on the new instance $ID"
    asked=yes
    cloud rds restore-db-instance-to-point-in-time --source-db-instance-identifier "$SOURCE_DB" --target-db-instance-identifier "$ID" \
        --restore-time "$at" --db-instance-class "$class" --no-multi-az --no-publicly-accessible --no-deletion-protection \
        --db-subnet-group-name "$DB_SUBNET_GROUP" --vpc-security-group-ids "$DB_SECURITY_GROUP" --db-parameter-group-name "$DB_PARAMETER_GROUP" \
        --tags Key=trovato:drill,Value=restore >/dev/null
    # The waiter gives up after 30 minutes; a large database may take two.
    for n in 1 2 3; do
        slow aws rds wait db-instance-available --db-instance-identifier "$ID" && break
        [[ "$n" -lt 3 ]] || die "the restored instance is not available"
    done
    PGHOST="$(cloud rds describe-db-instances --db-instance-identifier "$ID" --query 'DBInstances[0].Endpoint.Address' --output text)"
    export PGHOST PGPORT=5432 PGDATABASE="$DB_NAME" PGSSLMODE=verify-full PGSSLROOTCERT=/etc/rds-ca/ca.pem
    # Through the environment: a command line is there for every process to read.
    enc() { V="$1" jq -rn 'env.V | @uri'; }
    site_app="postgres://$(enc "$APP_USER"):$(enc "$APP_PASSWORD")@$PGHOST:5432/$DB_NAME?sslmode=verify-full&sslrootcert=/etc/rds-ca/ca.pem"
    database_url="postgres://$(enc "$PGUSER"):$(enc "$PGPASSWORD")@$PGHOST:5432/$DB_NAME?sslmode=verify-full&sslrootcert=/etc/rds-ca/ca.pem"
    redis_url=redis://127.0.0.1:6379
fi

if [[ "$dry" == yes ]]; then
    echo "== the files, into $target_bucket"
    cloud s3api list-object-versions --bucket "$source_bucket" --prefix files/ --output json
    cloud s3api copy-object --bucket "$target_bucket" --key 'files/<path>' --copy-source "$source_bucket/files/<path>?versionId=<version>"
    echo "== the checks, each against the copy"
    cloud s3api list-objects-v2 --bucket "$target_bucket" --prefix files/ --output json
    cloud s3api get-object --bucket "$target_bucket" --key 'files/<path>' '<file>'
    echo "== deleting it"
    exit 0
fi

# The copy must do none of the site's outside work a second time: mail,
# messages, jobs, webhooks and timers that waited at the restore point go.
sql >/dev/null <<'SQL'
DELETE FROM mail_outbox WHERE status IN ('queued', 'sending');
DELETE FROM message_outbox WHERE status IN ('queued', 'sending');
DELETE FROM plugin_queue;
DELETE FROM scheduled_timer;
SQL
# Nor may what the checks do reach anyone: the drill's own administrator is a
# new user, which a webhook may announce.
[[ "$(sql -c "SELECT to_regclass('webhook') IS NOT NULL")" == f ]] || sql -c "UPDATE webhook SET active = false"

# ── the files ───────────────────────────────────────────────────────────────
echo "== the files, as they were at $at"
[[ "$mode" == aws ]] || aws s3api create-bucket --bucket "$target_bucket" >/dev/null
files_rc=0
slow "$HERE/restore-files.sh" --from "$source_bucket" --to "$target_bucket" --at "$at" || files_rc=$?
if [[ "$files_rc" -ne 0 ]]; then bad "every file the database names is back"; else ok "every file the database names is back"; fi

# ── the site ────────────────────────────────────────────────────────────────
echo "== the site"
admin="drill-$(openssl rand -hex 4)"
password="$(openssl rand -hex 24)"
role="$(sql -c "SELECT name FROM roles WHERE is_admin AND tenant_id IS NULL ORDER BY created LIMIT 1")"
[[ -n "$role" ]] || role="$(sql -c "SELECT name FROM roles WHERE is_admin ORDER BY created LIMIT 1")"
# A site's administrator roles require a second factor (B676), which the
# drill's administrator, signing in with a password to read private files,
# has not got. On a copy of such a schema it holds a role of its own with the
# every permission setting and no second factor; the copy is thrown away.
if [[ "$(sql -c "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = 'roles' AND column_name = 'requires_second_factor')")" == t ]]; then
    role="drill_$(openssl rand -hex 4)"
    sql -v role="$role" >/dev/null <<'SQL'
INSERT INTO roles (id, name, machine_name, is_admin, requires_second_factor)
VALUES (gen_random_uuid(), :'role', :'role', true, false);
SQL
fi
s3_env=(S3_BUCKET="$target_bucket" S3_PREFIX=files FILE_STORAGE=s3)
if [[ "$mode" == local ]]; then
    s3_env+=(S3_REGION="${AWS_DEFAULT_REGION:-us-east-1}" S3_ENDPOINT="$site_s3_endpoint" S3_ALLOW_HTTP=true AWS_ACCESS_KEY_ID="$AWS_ACCESS_KEY_ID" AWS_SECRET_ACCESS_KEY="$AWS_SECRET_ACCESS_KEY")
fi
printf '%s\n' "$password" >"$share/password"
cat >"$share/site.sh" <<'SH'
# Run by the site's container (restore-drill.sh).
set -u
cd /app
. /drill/env
# The drill asks over plain HTTP, so its session cookie cannot be Secure, and
# Trovato refuses that for a site whose own address is https://.
case "${SITE_URL:-}" in https://*) export SITE_URL="http://${SITE_URL#https://}" ;; esac
if [ ! -e /drill/status.rc ]; then
    DATABASE_URL="$OWNER_DATABASE_URL" ./trovato migrate --status >/drill/status.log 2>&1
    echo $? >/drill/status.rc
fi
if [ ! -e /drill/admin.rc ]; then
    ./trovato user create "$DRILL_ADMIN" --mail "$DRILL_ADMIN@drill.invalid" </drill/password >/drill/admin.log 2>&1 &&
        ./trovato user role-add "$DRILL_ADMIN" "$DRILL_ROLE" >>/drill/admin.log 2>&1
    echo $? >/drill/admin.rc
fi
unset OWNER_DATABASE_URL
# The drill drops what making that account queued before anything could run it.
until [ -e /drill/serve ]; do sleep 1; done
exec ./trovato serve
SH
# No SMTP host and no mail plugin named: a mail the copy makes goes nowhere.
write_env "${s3_env[@]}" DATABASE_URL="$site_app" OWNER_DATABASE_URL="$database_url" REDIS_URL="$redis_url" \
    JWT_SECRET="$(openssl rand -hex 32)" MIGRATE_ON_START=false CRON_INTERVAL_SECS=0 COOKIE_SECURE=never SLOT_MAIL_TRANSPORT=builtin SMTP_HOST= \
    UPLOADS_DIR=/tmp/uploads PAGEFIND_OUTPUT_DIR=/tmp/pagefind DRILL_ADMIN="$admin" DRILL_ROLE="$role"
if [[ "$mode" == local ]]; then
    # The caller's own, when set: in the cluster the site's ConfigMap has them.
    contain -e SITE_URL -e TENANT_RESOLUTION_METHOD -e NETWORK_HOST -e BASE_DOMAIN --name "$ID-site" --user "$(id -u):$(id -g)" --tmpfs /tmp:mode=1777 --read-only -v "$share:/drill" -p 127.0.0.1::3000 "$image" sh /drill/site.sh
    site="$site:$(host_port "$ID-site" 3000)"
fi
# The command reports and exits 0 whatever it found. Migrations of a newer
# release (unknown) are fine: that is a site after a rollback.
if wait_file status.rc 300 "migrate --status" && [[ "$(cat "$share/status.rc")" == 0 ]] &&
    grep -q '^Pending: 0$' "$share/status.log" && ! grep -q '^Problem: ' "$share/status.log"; then
    ok "trovato migrate --status: the image and the restored schema fit"
else
    bad "trovato migrate --status: the image and the restored schema fit"
    sed 's/^/     /' "$share/status.log" 2>/dev/null || true
    # Servers wait for a migration, so nothing below would be answered.
    if grep -q '^Pending: [1-9]' "$share/status.log" 2>/dev/null; then exit 1; fi
fi
admin_ok=no
if wait_file admin.rc 300 "the drill's administrator" && [[ "$(cat "$share/admin.rc")" == 0 ]]; then
    admin_ok=yes
else
    bad "an administrator for the checks"
    sed 's/^/     /' "$share/admin.log" 2>/dev/null || true
fi

sql -c "DELETE FROM plugin_queue"
touch "$share/serve"

# get <file> <path> [curl options]: the status; the body in <file>. A hosted
# site answers by its host name.
host=()
[[ -z "${SMOKE_HOST:-}" ]] || host=(-H "Host: $SMOKE_HOST")
get() {
    local out="$1" path="$2"
    shift 2
    curl -sS --max-time 20 -o "$out" -w '%{http_code}' ${host[@]+"${host[@]}"} "$@" "$site$path" || true
}
code=000
for _ in $(seq 180); do
    code="$(get "$work/ready" /health/ready 2>/dev/null)"
    [[ "$code" == 200 ]] && break
    sleep 1
done
if [[ "$code" != 200 ]]; then
    bad "/health/ready (answered $code)"
    if [[ "$mode" == local ]]; then docker logs --tail 20 "$ID-site" 2>&1 | sed 's/^/     /'; fi
    exit 1
fi
ok "/health/ready"
took=$(($(date +%s) - started))
echo "restored in $took s (target $RTO_SECS s)"
[[ "$took" -le "$RTO_SECS" ]] || bad "the copy was back within $RTO_SECS s"

# ── the checks ──────────────────────────────────────────────────────────────
tenant="$(sql -c "SELECT id FROM tenant ORDER BY created, id LIMIT 1")"
# The newest published content, until one is open to an anonymous reader (a type
# may be closed to them); an error page on the way is a failure of its own. Content
# alone: the profiles of new accounts, and comments, are items without such a page.
page="" broken=""
while read -r id; do
    [[ -n "$id" ]] || continue
    code="$(get "$work/page" "/item/$id")"
    case "$code" in
        200) page="/item/$id"; break ;;
        5*|000) broken="$broken /item/$id ($code)" ;;
    esac
done < <(sql -v tenant="$tenant" <<<"SELECT id FROM item WHERE kind = 0 AND status = 1 AND tenant_id = :'tenant' ORDER BY changed DESC, id LIMIT 50")
[[ -z "$broken" ]] || bad "pages with an error:$broken"
if [[ -n "$page" ]]; then ok "public page $page"; else bad "public page: none of the 50 newest published content items is open to an anonymous reader"; fi

# Files an anonymous reader must be refused, served to an administrator byte
# for byte as the bucket holds them.
if [[ "$admin_ok" == yes ]]; then
    code="$(jq -n --arg u "$admin" --rawfile p "$share/password" '{username: $u, password: ($p | rtrimstr("\n"))}' |
        get "$work/login" /user/login/json -c "$work/cookies" -H 'Content-Type: application/json' --data-binary @-)"
    [[ "$code" == 200 ]] || bad "the drill's administrator signs in (answered $code)"
fi
check_private() { # check_private <what> <path>
    local url
    url="/files/$(jq -rn --arg p "$2" '$p | split("/") | map(@uri) | join("/")')"
    code="$(get "$work/anonymous" "$url")"
    case "$code" in
        403|404) ok "$1 $url refused to an anonymous reader" ;;
        *) bad "$1 $url: an anonymous reader is answered $code" ;;
    esac
    code="$(get "$work/served" "$url" -b "$work/cookies")"
    rm -f "$work/stored"
    aws s3api get-object --bucket "$target_bucket" --key "files/$2" "$work/stored" >/dev/null 2>&1 || true
    if [[ "$code" == 200 && -s "$work/stored" ]] && cmp -s "$work/served" "$work/stored"; then
        ok "$1 served to an administrator, as stored"
    else
        bad "$1 served to an administrator, as stored (answered $code)"
    fi
}
# One of the drill's own, which is private whatever the site holds: an upload no
# item uses yet is its owner's.
own="drill/$admin.txt"
printf 'private to %s\n' "$admin" >"$work/own"
aws s3api put-object --bucket "$target_bucket" --key "files/$own" --body "$work/own" >/dev/null || bad "the drill's own file could not be stored"
sql -v tenant="$tenant" -v admin="$admin" -v uri="local://$own" >/dev/null <<'SQL' || bad "the drill's own file got no row"
INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed, tenant_id)
SELECT gen_random_uuid(), id, 'drill.txt', :'uri', 'text/plain', 1, 1, extract(epoch FROM now())::bigint, extract(epoch FROM now())::bigint, :'tenant'
FROM users WHERE name = :'admin';
SQL
check_private "the drill's own file" "$own"
# And one that was restored: the newest that only unpublished items use.
private="$(sql -v tenant="$tenant" <<<"SELECT substr(f.uri, 9) FROM file_managed f WHERE f.uri LIKE 'local://%' AND f.tenant_id = :'tenant' AND EXISTS (SELECT 1 FROM item_reference r WHERE r.target_id = f.media_id) AND NOT EXISTS (SELECT 1 FROM item_reference r JOIN item i ON i.id = r.source_id WHERE r.target_id = f.media_id AND i.status <> 0) ORDER BY f.changed DESC, f.id LIMIT 1")"
if [[ -n "$private" ]]; then check_private "private file" "$private"; else echo "note no restored file is used by unpublished items alone: only the drill's own was checked"; fi

waiting="$(sql -c "SELECT (SELECT count(*) FROM mail_outbox WHERE status IN ('queued', 'sending')) + (SELECT count(*) FROM message_outbox WHERE status IN ('queued', 'sending')) + (SELECT count(*) FROM plugin_queue) + (SELECT count(*) FROM scheduled_timer)")"
if [[ "$waiting" == 0 ]]; then ok "nothing waits to be sent from the copy"; else bad "nothing waits to be sent from the copy ($waiting do)"; fi

# Of what is in the copy's bucket, all of it is named by the database: a
# second look, at the bucket itself, through the same rules.
sql -c "SELECT 'files/' || substr(uri, 9) FROM (SELECT uri FROM file_managed UNION SELECT uri FROM site_static_file) f WHERE uri LIKE 'local://%'" >"$work/names"
strays="$(aws s3api list-objects-v2 --bucket "$target_bucket" --prefix files/ --output json |
    jq -r --rawfile names "$work/names" '($names | split("\n") | map({key: ., value: true}) | from_entries) as $named
        | (.Contents // [])[].Key | select(($named[.] or $named[sub("^files/styles/[^/]+/"; "files/")]) | not) | select(test("^files/\\.trovato-") | not)')"
if [[ -z "$strays" ]]; then ok "every stored file has a row"; else bad "every stored file has a row; without one: $(head -n 3 <<<"$strays" | tr '\n' ' ')"; fi

echo
if [[ "$FAILS" -ne 0 ]]; then
    echo "restore drill: $FAILS check(s) failed"
    exit 1
fi
echo "restore drill: passed"
