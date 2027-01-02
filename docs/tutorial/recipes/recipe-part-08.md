# Recipe: Part 8: Production ready

> **Synced with:** `docs/tutorial/part-08-production-ready.md`
> **Sync hash:** 86a507ca
> **Last verified:** 2026-11-29
>
> Before you start, run `docs/tutorial/recipes/sync-check.sh` to check that this recipe matches the current tutorial.

---

## Prerequisites

- Part 7 finished. Admin `admin` / `ritrovo-tutorial-pw`.
- `openssl` (any recent version).
- Kernel `ghcr.io/jeremyandrews/trovato:nightly-cad74d6`; Ritrovo at `f48b9a10ea42b81746d2665500c578d8345ec7a1`.
- Run every command from inside the `ritrovo/` checkout. Files with secrets and backups go in its parent directory.
- Port 3001 free on the host (Step 4).

---

## Step 1: Settings that change for production

### 1.1 The env file

`[CLI]`

```bash
umask 077
cat > ../ritrovo.env <<EOF
JWT_SECRET=$(openssl rand -hex 32)
METRICS_TOKEN=$(openssl rand -hex 32)
HEALTH_TOKEN=$(openssl rand -hex 32)
CRON_KEY=$(openssl rand -hex 32)
EOF
```

If you set `SMTP_*` variables in Part 6, add them to `../ritrovo.env`, one `NAME=value` line each.

### 1.2 Recreate the kernel

`[CLI]`

```bash
docker rm -f ritrovo-kernel

docker run --rm -v ritrovo-index:/index -v ritrovo-uploads:/uploads alpine \
  chown -R 10001:10001 /index /uploads

docker run -d --name ritrovo-kernel --network ritrovo -p 3000:3000 \
  --env-file ../ritrovo.env \
  -e DATABASE_URL=postgres://trovato:trovato@ritrovo-postgres:5432/ritrovo \
  -e REDIS_URL=redis://ritrovo-redis:6379/0 \
  -e SITE_URL=http://localhost:3000 \
  -e COOKIE_SECURE=never \
  -e RUST_LOG=info,sqlx=warn,tower_http=warn \
  -e PLUGINS_DIR=/app/plugins:/ritrovo/overlay/plugins \
  -e PLUGIN_OVERRIDES=ritrovo_importer \
  -e TEMPLATES_DIR=/app/templates:/ritrovo/docs/tutorial/templates \
  -e STATIC_DIR=/var/lib/ritrovo/index:/app/static:/ritrovo/docs/tutorial/static \
  -e UPLOADS_DIR=/var/lib/ritrovo/uploads \
  -v "$PWD":/ritrovo:ro \
  -v ritrovo-index:/var/lib/ritrovo/index \
  -v ritrovo-uploads:/var/lib/ritrovo/uploads \
  ghcr.io/jeremyandrews/trovato:nightly-cad74d6
```

Wait a few seconds, then:

```bash
. ../ritrovo.env
curl -s http://localhost:3000/health
curl -s -H "Authorization: Bearer $HEALTH_TOKEN" http://localhost:3000/health
```

**Verify:** The first answer is `{"status":"healthy"}`. The second is the detailed report; its `services` part has `["oauth",{"status":"Healthy"}]` in the `optional` list. If a token is shorter than 32 characters the kernel does not start, and `docker logs ritrovo-kernel` says:

```text
Error: failed to load configuration

Caused by:
    HEALTH_TOKEN must be at least 32 characters (for example `openssl rand -hex 32`)
```

The kernel logs at start:

```text
COOKIE_SECURE=never: the session cookie is not Secure and is sent over plain HTTP. Use this only for a plain HTTP LAN or development site, never on the internet.
```

---

## Step 2: Caching

`[CLI]`

```bash
docker exec ritrovo-kernel ./trovato cache clear
```

**Verify:**

```text
Cleared: permissions, users, items, field_access, content_types, categories, gather, redirects, locale, menus, text_formats, themes, site_config, languages.
Running servers have dropped their cached copies; the next request reads the database.
```

`[UI]` Go to **Configuration > Performance** (`/admin/config/performance`) and click **Clear all caches**.

**Verify:** The page lists what it cleared and says `Done: Caches cleared.` The site log records the click as an error, `very slow request (>5x threshold)`; that entry is expected.

---

## Step 3: Watching it

### 3.1 Probes

`[CLI]`

```bash
curl -s http://localhost:3000/health         # {"status":"healthy"}
curl -s http://localhost:3000/health/live    # {"status":"alive"}
curl -s http://localhost:3000/health/ready   # {"status":"ready"}
```

**Verify:** Each prints the answer in its comment.

### 3.2 Metrics

`[CLI]` In a new terminal, run `. ../ritrovo.env` first.

```bash
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3000/metrics
curl -s -H "Authorization: Bearer $METRICS_TOKEN" http://localhost:3000/metrics | tail -n 1
```

**Verify:**

```text
404
# EOF
```

### 3.3 The site log

`[UI]` Go to **Reports > Recent log messages** (`/admin/reports/log`).

**Verify:** The **Site log** has filters **Message contains**, **Level** and **Type**. On the test site it was full of rows like:

```text
services::ai_provider | AI provider call failed | http_status=401 model=text-embedding-3-small operation=embedding provider=0193a5a0-0005-7000-8000-000000000002
circuit_breaker | circuit breaker opening after reaching failure threshold | breaker=ai_provider:embedding failures=3 threshold=3
```

### 3.4 The status report

`[UI]` Go to **Reports > Status report** (`/admin/reports/status`).

**Verify:** Every check is OK but one warning:

```text
Session cookies | Warning | Sent over plain HTTP
```

### 3.5 The cron report

`[UI]` Go to **Reports > Cron** (`/admin/reports/cron`).

**Verify:** The **Built-in scheduler** panel says `On: this server calls cron on its own every 300 seconds, with no external caller needed.` and has a **Scheduled interval (seconds)** form.

### 3.6 Timing a page

`[UI]` Signed in as `admin`, open any page with the browser's developer tools on the network tab.

**Verify:** The `Server-Timing` response header shows database time and query count, cache gets and misses, plugin calls and rendering.

---

## Step 4: Backups and restore

### 4.1 Take the backup

`[CLI]`

```bash
docker exec ritrovo-postgres pg_dump -U trovato -Fc ritrovo > ../ritrovo.dump
docker run --rm -v ritrovo-uploads:/src:ro alpine \
  tar -C /src -czf - . > ../ritrovo-uploads.tgz
```

**Verify:** `../ritrovo.dump` and `../ritrovo-uploads.tgz` exist. On the test machine the dump wrote 1.5 MB.

### 4.2 Restore into a fresh database

`[CLI]`

```bash
docker run -d --name ritrovo-restore-postgres --network ritrovo \
  -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=ritrovo \
  -v ritrovo-restore-pg:/var/lib/postgresql/data \
  pgvector/pgvector:pg16

docker run -d --name ritrovo-restore-redis --network ritrovo redis:7-alpine
```

Check until it says `accepting connections`, wait two seconds, and check again:

```bash
docker exec ritrovo-restore-postgres pg_isready -U trovato
```

Then:

```bash
docker exec -i ritrovo-restore-postgres \
  pg_restore -U trovato -d ritrovo --no-owner < ../ritrovo.dump

docker run --rm -i -v ritrovo-restore-uploads:/dst alpine \
  tar -C /dst -xzf - < ../ritrovo-uploads.tgz

docker run --rm -v ritrovo-restore-index:/index -v ritrovo-restore-uploads:/uploads alpine \
  chown -R 10001:10001 /index /uploads
```

**Verify:** `pg_isready` says `accepting connections` twice, two seconds apart, before the restore.

### 4.3 Start a second kernel on it

`[CLI]`

```bash
docker run -d --name ritrovo-restore-kernel --network ritrovo -p 3001:3000 \
  --env-file ../ritrovo.env \
  -e DATABASE_URL=postgres://trovato:trovato@ritrovo-restore-postgres:5432/ritrovo \
  -e REDIS_URL=redis://ritrovo-restore-redis:6379/0 \
  -e SITE_URL=http://localhost:3001 \
  -e COOKIE_SECURE=never \
  -e RUST_LOG=info,sqlx=warn,tower_http=warn \
  -e PLUGINS_DIR=/app/plugins:/ritrovo/overlay/plugins \
  -e PLUGIN_OVERRIDES=ritrovo_importer \
  -e TEMPLATES_DIR=/app/templates:/ritrovo/docs/tutorial/templates \
  -e STATIC_DIR=/var/lib/ritrovo/index:/app/static:/ritrovo/docs/tutorial/static \
  -e UPLOADS_DIR=/var/lib/ritrovo/uploads \
  -v "$PWD":/ritrovo:ro \
  -v ritrovo-restore-index:/var/lib/ritrovo/index \
  -v ritrovo-restore-uploads:/var/lib/ritrovo/uploads \
  ghcr.io/jeremyandrews/trovato:nightly-cad74d6
```

```bash
curl -s http://localhost:3001/health/ready
```

**Verify:** <http://localhost:3001/conferences> shows the same conferences.

`[UI]` Sign in on <http://localhost:3001> as `admin`. Signing in on 3001 signs you out of 3000, and back.

`[UI]` Compare the item count with the original: open **Content > Content** (`/admin/content`, no filter) on `localhost:3000` (sign back in there first) and on `localhost:3001`, and read the result count each reports at the top of the list.

**Verify:** The two counts match.

### 4.4 The search index

`[CLI]`

```bash
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3001/static/pagefind/pagefind-entry.json
```

**Verify:** `404`.

`[UI]` On 3001, open **Reports > Cron** and click **Run cron now**. Run the same `curl` again.

**Verify:** It prints `200`. The log says `search index: full build reason=the live directory /var/lib/ritrovo/index/pagefind has no pagefind-entry.json`.

### 4.5 Maintenance mode

`[UI]` On 3001, go to **Configuration > Site settings** (`/admin/config/site`). In **Maintenance mode**, check **Put the site into maintenance mode** and click **Save maintenance mode**. Open <http://localhost:3001/conferences> in a private window.

**Verify:** The settings page warns `The site is in maintenance mode. Visitors get a 503 and the message below.` The private window gets 503 with `Retry-After: 300` and the message. As `admin` you still see the whole site.

`[UI]` Uncheck the box and click **Save maintenance mode**.

### 4.6 Clean up

`[CLI]`

```bash
docker rm -f ritrovo-restore-kernel ritrovo-restore-postgres ritrovo-restore-redis
docker volume rm ritrovo-restore-pg ritrovo-restore-index ritrovo-restore-uploads
```

`[UI]` Sign in on <http://localhost:3000> again.

### 4.7 Export the configuration

`[CLI]`

```bash
docker exec ritrovo-kernel ./trovato config export /tmp/site-config
docker cp ritrovo-kernel:/tmp/site-config ../ritrovo-site-config
cd ../ritrovo-site-config
git init
git add .
git commit -m "Ritrovo site configuration"
cd ../ritrovo
```

**Verify:** The export prints `Exported N config entities (/tmp/site-config)` with counts per kind and 3 warnings naming gathers from the kernel's OAuth2, scheduled publishing and webhook plugins. On the test site:

```text
Exported 5962 config entities (/tmp/site-config)
  category: 3
  gather_query: 24
  image_style: 3
  item: 5700
  ...
  url_alias: 55
  variable: 19
3 warning(s):
  warning: not exported: gather query 'oauth_client_admin_list' is invalid, so no import would accept it: Base table 'oauth_client' may not be read by a gather
  ...
```

Your counts differ.

---

## Step 5: Upgrades

`[CLI]`

```bash
docker exec ritrovo-kernel ./trovato migrate --status
```

**Verify:** On `nightly-cad74d6` with Ritrovo's plugins, the test site showed:

```text
Kernel: 101 applied, 0 pending, 0 unknown (applied by a newer release)
Plugin ritrovo_access: 0 applied, 0 pending, 0 unknown
...
Plugin trovato_webhooks: 3 applied, 0 pending, 0 unknown
Pending: 0
```

`[CLI]` Only when a new image exists: replace `NEWSHA` with its tag.

```bash
docker run --rm --network ritrovo \
  -e DATABASE_URL=postgres://trovato:trovato@ritrovo-postgres:5432/ritrovo \
  -e REDIS_URL=redis://ritrovo-redis:6379/0 \
  -e PLUGINS_DIR=/app/plugins:/ritrovo/overlay/plugins \
  -e PLUGIN_OVERRIDES=ritrovo_importer \
  -v "$PWD":/ritrovo:ro \
  ghcr.io/jeremyandrews/trovato:nightly-NEWSHA ./trovato migrate --dry-run
```

**Verify:** It prints `Would apply N migration(s):` and their names, and changes nothing. To move, take a backup and rerun Step 1.2 with the new tag.

---

## Step 6: Deploying

`[UI]` Change an alias and add a redirect for the old address:

1. Go to **Structure > URL aliases** (`/admin/structure/aliases`), type `wasmcon` in **Alias or source contains** and click **Filter**.
2. Click **Edit /conferences/wasmcon-online-2027**, change **Alias path** to `/conferences/wasmcon-2027`, and click **Save changes**.
3. Check that `/conferences/wasmcon-online-2027` now answers 404.
4. Go to **Configuration > Redirects** (`/admin/config/redirects`) and click **Add redirect**. Set **Source path** to `/conferences/wasmcon-online-2027` and **Destination** to `/conferences/wasmcon-2027`. Leave **Redirect type** at `301 Moved Permanently` and **Language** blank. Click **Create redirect**.

`[CLI]`

```bash
curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' \
  http://localhost:3000/conferences/wasmcon-online-2027
```

**Verify:**

```text
301 http://localhost:3000/conferences/wasmcon-2027
```
