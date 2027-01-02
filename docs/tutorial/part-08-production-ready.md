# Part 8: Production ready

Ritrovo works on your machine. Now you get it ready to run in public. You give
the kernel the secrets and settings a public site needs, learn what it caches
and how to clear it, watch it through its probes, metrics and logs, take a
backup and restore it into a second, fresh copy of the site, and learn how an
upgrade and a move to more than one server go. At the end your configuration
sits in its own git repository, you have restored a backup and checked it, and
`/metrics` answers only to its token.

| | |
| :- | :- |
| You need | Part 7 finished, and `openssl` (any recent version) |
| Kernel | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` |
| Time | about 45 minutes |

Run every command in this part from inside your `ritrovo/` checkout, as in
Part 2. A few files go next to it, in its parent directory, so nothing secret
ends up in the checkout.

## Step 1: Settings that change for production

The kernel reads its settings from the environment once, at start. Some of them
are secrets, and a secret should not sit in your shell history or in a command
you paste into a ticket. Put them in a file beside the checkout that only you
can read:

```bash
umask 077
cat > ../ritrovo.env <<EOF
JWT_SECRET=$(openssl rand -hex 32)
METRICS_TOKEN=$(openssl rand -hex 32)
HEALTH_TOKEN=$(openssl rand -hex 32)
CRON_KEY=$(openssl rand -hex 32)
EOF
```

`openssl rand -hex 32` prints 64 random hexadecimal characters. Each secret:

- **`JWT_SECRET`** signs the tokens of the bundled OAuth2 plugin,
  `trovato_oauth2`. A new site has that plugin off from kernel 0.107 (the image
  this tutorial pins is older and has it on). With the plugin on and no secret,
  the plugin is loaded
  but OAuth2 is off, and every start logs the INFO line
  `OAuth2 is off: set JWT_SECRET (32 bytes or more) to turn it on`. The kernel
  needs at least 32 bytes and switches OAuth2 off with a shorter one, which it
  logs as an error.
- **`METRICS_TOKEN`** opens `/metrics` to whoever sends it as a bearer token.
  Without it, `/metrics` answers 404 to everyone outside the container.
- **`HEALTH_TOKEN`** does the same for the detailed health report.
- **`CRON_KEY`** is the secret in `/cron/{key}`, the address an outside caller
  uses to run the scheduled tasks. Unset or empty, HTTP cron is switched off and
  the route refuses every key; the built-in scheduler still runs cron. Generate
  one with `openssl rand -hex 32`.

`METRICS_TOKEN` and `HEALTH_TOKEN` must be at least 32 characters. With a shorter
one the kernel refuses to start, and `docker logs ritrovo-kernel` says why:

```text
Error: failed to load configuration

Caused by:
    HEALTH_TOKEN must be at least 32 characters (for example `openssl rand -hex 32`)
```

If you set the `SMTP_*` variables in Part 6, add them to `../ritrovo.env` too,
one `NAME=value` line each, so the new container keeps sending mail.
`SMTP_PASSWORD` is a secret and belongs in that file, not on the command line.

Now create the kernel container again, with the file and the new settings. Your
content is in Postgres and survives, as it did in Part 2:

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

As in Part 2, the first command gives the two volumes to the user a newer image
runs as.

What changed since Part 2:

- **`--env-file ../ritrovo.env`** passes the four secrets in. `CRON_KEY` is no
  longer on the command line.
- **`SITE_URL`** is the address the public uses. The kernel builds every
  absolute link from it: the sitemap, `robots.txt`, each page's canonical link
  and `og:url`, and feed links. Unset, it is `http://localhost:{PORT}`, and the
  kernel warns at start that feed links, feed ids and the sitemap will point at
  it. On your machine `http://localhost:3000` is the right value, so the warning
  stays; on a real site it is `https://` and your domain.
- **`CRON_INTERVAL_SECS` is gone.** The built-in scheduler goes back to its
  default, every 300 seconds. Thirty seconds was for watching the import in
  Part 2.
- **`RUST_LOG`** sets what the container's log shows. Without it the kernel logs
  a debug line for every request, and `docker logs` is hard to read. This is the
  value Ritrovo's own demo uses. To log Trovato's telemetry spans as well, add
  `trovato::telemetry=trace` to it.

Wait a few seconds and check that the secrets took:

```bash
. ../ritrovo.env
curl -s http://localhost:3000/health
curl -s -H "Authorization: Bearer $HEALTH_TOKEN" http://localhost:3000/health
```

The first answer is `{"status":"healthy"}`, all a stranger gets. The second is
the detailed report, and in its `services` part the `optional` list now has
`["oauth",{"status":"Healthy"}]`. Before the change it read
`["oauth",{"detail":"not configured","status":"Unavailable"}]`, as the `email`
entry still does, because no SMTP server is set. The dashboard's **Recent
errors** panel still lists the old `JWT_SECRET` entries: it shows the site
log's last 24 hours, and they drop out of it once they are a day old.

### The session cookie

`COOKIE_SECURE=never` is still there, and on your machine it has to be. The
kernel's default is `always`: the session cookie is marked `Secure`, so a browser
sends it back only over HTTPS. The only other value is `never`, and the kernel
refuses anything else. `never` sends the sign-in cookie over plain HTTP, and the
kernel says so at start:

```text
COOKIE_SECURE=never: the session cookie is not Secure and is sent over plain HTTP. Use this only for a plain HTTP LAN or development site, never on the internet.
```

The status report (Step 3) and the site settings page say the same.

The kernel will not let you take `never` to a public site by mistake. With an
`https://` `SITE_URL` it refuses to start:

```text
COOKIE_SECURE=never is refused because SITE_URL (https://ritrovo.example) is https://: a site served over HTTPS must keep its session cookie Secure. Unset COOKIE_SECURE, or set it to always.
```

The day the site goes to HTTPS, set `SITE_URL` to its `https://` address and
remove the `COOKIE_SECURE` line. Step 6 shows that setup.

Chrome and Firefox keep a `Secure` cookie on `http://localhost`, so sign-in
with the default works there; Safari does not, as Part 1 says. On a plain
HTTP address other than localhost, such as one on your local network, sign-in
with the default fails with `Invalid or expired form token. Please try again.`
(a 400), because the browser never sends the cookie back.

### Rate limits

The kernel counts requests per client address in Redis and answers `429 Too
many requests` past the limit, with `Retry-After`. The counts are per minute
unless noted:

| Bucket | Limit | Bucket | Limit |
| :- | :- | :- | :- |
| `login` | 5 | `search` | 20 |
| `register` | 3 an hour | `comment` | 4 |
| `forms` | 30 | `uploads` | 10 |
| `api` | 100 | `ai_assist` | 10 |
| `page` | 600 | `static` | 2000 |

There are more, for mail, password recovery and the search AI stages. You can
change a count, not its window, with an environment variable named after the
bucket, such as `TROVATO_RATE_LIMIT_LOGIN=10`, or with the site setting
`rate_limit.login`. The variable wins. The kernel ignores a value that is not a
positive whole number and logs a warning.

The address a limit counts is only right when the kernel knows the client's real
address. Behind a proxy that needs `TRUSTED_PROXIES`, in Step 6.

## Step 2: Caching

The kernel keeps copies of what it reads often, in two places.

1. **In each server's memory**, one cache per kind of thing: permissions, users,
   items, field access, content types, categories, gathers, redirects, locale,
   menus, text formats, themes, site settings and languages. When the kernel
   writes one of these, it drops its own copy and bumps a counter for that kind
   in Redis. Every server reads the counters every 250 milliseconds and drops a
   kind whose counter moved. So a change made through the kernel shows on every
   server within about a quarter of a second.
2. **In Redis, shared by all servers**, with tags: search keeps its settings
   there. The kernel declares a cache interface for plugins too, but the plugin
   SDK has no binding for it, so a plugin cannot use it
   ([Caching](../plugin-development.md#caching)).

The kernel does not cache rendered pages. Static files go out with
`Cache-Control: public, max-age=86400`, a day. A page links each stylesheet and
script with a version made from the files' content (`?v=…`), so an upgrade
shows on the next page load; one asked for without its current version goes out
`no-cache`.

A plugin's database writes go through the kernel too. When a plugin writes to
`item` or `item_revision`, with a structured call or with
its own SQL, the server that ran the write drops its cached items before the call returns, and the kernel bumps the items counter so every other server drops its
cached items within a quarter of a second. So Ritrovo's editorial screen,
which moves a conference to another stage with its own SQL through the `db` host
interface, needs no help from the cache settings, and you leave them at their
defaults. Ritrovo's own demo sets `CACHE_TTL_ITEMS=10` for a gap this kernel has
closed.

A change made behind the kernel's back is the exception: a row changed with
`psql` bumps no counter. The kernel serves the old copy until it expires, or,
for content types and gather queries, until the next reload: those two caches
never expire their entries, so a type or query is never briefly missing, and
each server instead rereads all of them from the database on a fixed interval.
Environment variables set how long that takes:

| Variable | Default |
| :- | :- |
| `CACHE_TTL` | 60 seconds |
| `CACHE_TTL_CONTENT_TYPES`, `CACHE_TTL_GATHER_QUERIES` (reload interval, not an expiry) | `CACHE_TTL` |
| `CACHE_TTL_PERMISSIONS` | `CACHE_TTL` |
| `CACHE_TTL_ITEMS`, `CACHE_TTL_USERS`, `CACHE_TTL_CATEGORIES` | 300 seconds |

When you change something behind the kernel's back, clear the caches instead
of waiting:

```bash
docker exec ritrovo-kernel ./trovato cache clear
```

```text
Cleared: permissions, users, items, field_access, content_types, categories, gather, redirects, locale, menus, text_formats, themes, site_config, languages.
Running servers have dropped their cached copies; the next request reads the database.
```

It takes about a second: it waits until every server has seen the change.
`--kind items` clears one kind. `trovato config import` clears the caches on its
own.

The admin pages have a button for the same thing. Go to **Configuration >
Performance** (`/admin/config/performance`) and click **Clear all caches**. The
page lists what it clears and says `Done: Caches cleared.` The click waits for
every server too, so the site log records it as an error,
`very slow request (>5x threshold)`; that entry is expected.

![The Performance page after Clear all caches, with the kinds it cleared](images/part-08/performance-cleared.png)

Clearing is safe at any time. The next requests are a little slower while the
copies fill again.

## Step 3: Watching it

### Probes

The kernel answers three health addresses, to anyone, never cached:

```bash
curl -s http://localhost:3000/health         # {"status":"healthy"}
curl -s http://localhost:3000/health/live    # {"status":"alive"}
curl -s http://localhost:3000/health/ready   # {"status":"ready"}
```

`/health/live` says the process is up; the image's own Docker health check
calls it every 10 seconds. `/health/ready` says the server can take traffic: a
load balancer sends requests only to a server that answers it. The details
(the database pool, Redis, each optional service) go only to a caller with the
`HEALTH_TOKEN`, or to one inside the container on the loopback address. Being
signed in as the administrator does not count.

### Metrics

In a new terminal, run `. ../ritrovo.env` first, so `$METRICS_TOKEN` is set.

```bash
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3000/metrics
curl -s -H "Authorization: Bearer $METRICS_TOKEN" http://localhost:3000/metrics | tail -n 1
```

```text
404
# EOF
```

Without the token, `/metrics` answers 404, the same as an address that does not
exist, and the same for the signed-in administrator. With it, you get Prometheus
text: request counts and durations by path, database query time, cache hits and
misses by cache, the database pool (`trovato_db_pool_size`, `_idle`, `_active`,
`_max`), uploads, rate limit rejections and the AI and mail circuit breakers.
Point your Prometheus at it with the token as a bearer credential.

Every response also carries a `Server-Timing` header. A visitor sees only the
total; signed in as the administrator, your browser's developer tools show the
breakdown: database time and queries, cache gets and misses, plugin calls and
rendering. The kernel logs a request slower than 100 milliseconds as `slow
request`. `SERVER_TIMING=all` gives everyone the full line, `off` nobody.

### The site log

Go to **Reports > Recent log messages** (`/admin/reports/log`). The **Site log**
keeps every warning and error, whatever `RUST_LOG` says, newest first. Filter by
**Message contains**, **Level** and **Type**.

![The site log filtered on "AI provider call failed": one row per failed embedding call](images/part-08/site-log.png)

Yours has rows like these:

```text
services::ai_provider | AI provider call failed | http_status=401 model=text-embedding-3-small operation=embedding provider=0193a5a0-0005-7000-8000-000000000002
circuit_breaker | circuit breaker opening after reaching failure threshold | breaker=ai_provider:embedding failures=3 threshold=3
```

Every item you saved since Part 2 queued a request for an embedding, and cron
sent it to the AI provider with no key. The provider said no. Part 9 explains
it and stops it. On the test site, further back, from the Part 2 import, were
many `plugin execute-raw failed` rows naming `duplicate key value violates
unique constraint "uniq_item_conference_source_id"`: two import jobs met the
same conference, and the database refused the second copy. They stop once the
import is done. `SYSTEM_LOG_RETENTION_DAYS` and `SYSTEM_LOG_MAX_ROWS` set how
long the kernel keeps the log.

### The status report

Go to **Reports > Status report** (`/admin/reports/status`). It checks the
kernel version and whether a newer one is out, the database and its schema,
Redis, cron, the uploads directory, the field indexes, the session cookie and
maintenance mode.

![The status report: every check OK but the session cookie](images/part-08/status-report.png)

On your machine one row is a warning:

```text
Session cookies | Warning | Sent over plain HTTP
```

That is `COOKIE_SECURE=never`. Behind TLS, with the line removed, it is OK.

### The cron report

**Reports > Cron** (`/admin/reports/cron`) shows the last run: when, on which
server (the container id), the result, how long it took, and what each task did.

![The cron report: the last run, and the built-in scheduler at 300 seconds](images/part-08/cron-report.png)

The **Built-in scheduler** panel now says
`On: this server calls cron on its own every 300 seconds, with no external caller needed.`
With `CRON_INTERVAL_SECS` gone, the panel has a form, **Scheduled interval
(seconds)**, which stores the interval as a site setting. The variable, when
set, wins over it.

## Step 4: Backups and restore

Take a backup now, and restore it into a second, fresh copy of the site that
runs beside the first: you only know a backup works once you have restored it.

The site keeps its state in three places:

| What | Where | Backed up by |
| :- | :- | :- |
| Content, users, comments, configuration, logs | Postgres, volume `ritrovo-pg` | `pg_dump` |
| Uploaded files | volume `ritrovo-uploads` | an archive of the volume |
| The browser search index | volume `ritrovo-index` | nothing: cron rebuilds it |

Redis holds sessions, caches and counters. It needs no backup; losing it signs
everyone out.

### Take the backup

```bash
docker exec ritrovo-postgres pg_dump -U trovato -Fc ritrovo > ../ritrovo.dump
docker run --rm -v ritrovo-uploads:/src:ro alpine \
  tar -C /src -czf - . > ../ritrovo-uploads.tgz
```

`-Fc` is Postgres's own compressed format, which `pg_restore` reads. On the test
machine, with 47 MB of database and 5,700 items, the dump took 0.2 seconds and
wrote 1.5 MB. The uploads archive took a third of a second.

### Restore it into a fresh database

Start a second Postgres and Redis, with volumes of their own. The dump creates
the `vector` extension, so the new Postgres must be the pgvector image too:

```bash
docker run -d --name ritrovo-restore-postgres --network ritrovo \
  -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=ritrovo \
  -v ritrovo-restore-pg:/var/lib/postgresql/data \
  pgvector/pgvector:pg16

docker run -d --name ritrovo-restore-redis --network ritrovo redis:7-alpine
```

The Postgres image restarts its server once while it creates the database, so
one good answer can come too early. Check until it says
`accepting connections`, wait two seconds, and check again:

```bash
docker exec ritrovo-restore-postgres pg_isready -U trovato
```

Then restore the database and the files:

```bash
docker exec -i ritrovo-restore-postgres \
  pg_restore -U trovato -d ritrovo --no-owner < ../ritrovo.dump

docker run --rm -i -v ritrovo-restore-uploads:/dst alpine \
  tar -C /dst -xzf - < ../ritrovo-uploads.tgz

docker run --rm -v ritrovo-restore-index:/index -v ritrovo-restore-uploads:/uploads alpine \
  chown -R 10001:10001 /index /uploads
```

On the test machine the restore took 1.8 seconds.

### Start a second kernel on it

The same command as your kernel, with the restored database, the new Redis, new
volumes and port 3001:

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

It was ready two seconds after start on the test machine, with every plugin
loaded and no migration to run. Check it:

```bash
curl -s http://localhost:3001/health/ready
```

Open <http://localhost:3001/conferences>: the same conferences. Sign in there
as `admin`. You have to, because the sessions were in the old Redis, and a
restore onto a new Redis signs everyone out. Your browser keeps one set of
cookies for `localhost` whatever the port, so signing in on 3001 signs you out
of 3000, and back.

Compare the item count with the original: open **Content > Content**
(`/admin/content`, no filter) on `localhost:3000` (sign back in there first)
and on `localhost:3001`, and read the result count each reports at the top of
the list. The two counts match.

One thing is missing at first: the browser search index.

```bash
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3001/static/pagefind/pagefind-entry.json
```

That prints `404`. The index is not in the database, and you did not copy its
volume. The kernel notices at its first cron run and builds it from the
database; its log says
`search index: full build reason=the live directory /var/lib/ritrovo/index/pagefind has no pagefind-entry.json`.
To have it now, open **Reports > Cron** on 3001 and click **Run cron now**. The
same `curl` then prints `200`. Until then the search page still answers from the
database, without the browser layer.

### Maintenance mode

The restored copy is a safe place to try maintenance mode, which you need for an
upgrade that cannot run while the site serves. On 3001, go to
**Configuration > Site settings** (`/admin/config/site`), check **Put the site
into maintenance mode** in the **Maintenance mode** section, and click **Save
maintenance mode**. The page warns
`The site is in maintenance mode. Visitors get a 503 and the message below.`

![Site settings with maintenance mode on](images/part-08/maintenance-on.png)

In a private window, <http://localhost:3001/conferences> now answers 503 with
`Retry-After: 300` and the message. You, as the administrator, still see the
whole site. Sign-in, static files, the health check and cron keep working, so a
load balancer does not take the server out.

![A visitor's view during maintenance](images/part-08/maintenance-visitor.png)

Uncheck the box and save to turn it off.

### Clean up

When you are done with the copy, remove it:

```bash
docker rm -f ritrovo-restore-kernel ritrovo-restore-postgres ritrovo-restore-redis
docker volume rm ritrovo-restore-pg ritrovo-restore-index ritrovo-restore-uploads
```

Sign in on <http://localhost:3000> again. Run the backup on a schedule, keep the
files somewhere other than the machine they came from, and restore one now and
then.

### A config export is not a backup

`trovato config export` writes your structure as files: content types, gathers,
roles, stages, tiles, menus, aliases, redirects, interface strings, site
settings and every item. It has no users, no comments and no logs, so a site
rebuilt from it has nobody to sign in. It does carry each uploaded file, as a
`file.*.yml` record with its bytes under `files/`, but not the image styles'
resized copies. It is what you keep in version control, beside the backup.

Export it out of the container and into a repository of its own:

```bash
docker exec ritrovo-kernel ./trovato config export /tmp/site-config
docker cp ritrovo-kernel:/tmp/site-config ../ritrovo-site-config
cd ../ritrovo-site-config
git init
git add .
git commit -m "Ritrovo site configuration"
cd ../ritrovo
```

On the test site the export took a third of a second:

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

Your counts differ. The three warnings name gathers that ship with the kernel's
own OAuth2, scheduled publishing and webhook plugins; they come back with those
plugins and nothing of yours is missing. The export writes no secret in the
clear: an AI provider file names its key's environment variable, and plugin
secrets become `env:TROVATO_SECRET_...` references. When you export again into a
directory that already holds a set, add `--clean` to remove the files of things
that no longer exist.

## Step 5: Upgrades

### Pin the image

You have run one image the whole tutorial, `nightly-cad74d6`, named by the
kernel commit it was built from. Keep naming the exact image you run, and move
to a new one on purpose. Ritrovo does this in `kernel-release.toml`, and its
script `scripts/sync-kernel-release.sh` is the one way it moves the pin: it
rewrites every place where naming the wrong kernel would break something (the
revs, the plugin manifests, the demo image), and then Ritrovo rebuilds its
plugins against the new SDK. A kernel loads a plugin built for its own major
version and the same or an older minor, so Ritrovo's plugins, built for 0.106,
keep loading on a newer 0.10x kernel until you rebuild them.

### See what an upgrade will do

The kernel tracks its schema migrations, and each plugin's, in the database:

```bash
docker exec ritrovo-kernel ./trovato migrate --status
```

```text
Kernel: 101 applied, 0 pending, 0 unknown (applied by a newer release)
Plugin ritrovo_access: 0 applied, 0 pending, 0 unknown
...
Plugin trovato_webhooks: 3 applied, 0 pending, 0 unknown
Pending: 0
```

On `nightly-cad74d6` with Ritrovo's plugins, the test site showed exactly
these numbers. Before you move to a new image, ask the new image what
it would apply, against your database, without changing anything. Replace
`NEWSHA` with the new image's tag:

```bash
docker run --rm --network ritrovo \
  -e DATABASE_URL=postgres://trovato:trovato@ritrovo-postgres:5432/ritrovo \
  -e REDIS_URL=redis://ritrovo-redis:6379/0 \
  -e PLUGINS_DIR=/app/plugins:/ritrovo/overlay/plugins \
  -e PLUGIN_OVERRIDES=ritrovo_importer \
  -v "$PWD":/ritrovo:ro \
  ghcr.io/jeremyandrews/trovato:nightly-NEWSHA ./trovato migrate --dry-run
```

It prints `Would apply N migration(s):` and their names. `--status` and
`--dry-run` change nothing.

### Move to it

On one server, an upgrade is the `docker rm -f` and `docker run` from Step 1,
with the new tag. Take a backup first. By default
(`MIGRATE_ON_START` true) the new kernel applies the pending migrations, the
kernel's then each plugin's, under one lock, and then serves.

To roll back, start the previous image again. The database is not rolled back:
the older kernel accepts the migrations the newer one applied. The exception is
a migration the new release's `UPGRADING.md` calls incompatible. That release
needs downtime: maintenance mode on, every server stopped, `trovato migrate`,
then the new image.

With more than one server, migrate as its own step. Set `MIGRATE_ON_START=false`
on the servers, run `trovato migrate` once from the new image, then roll the
servers. A server that starts on a schema that is behind waits, answers only its
probes, and logs
`MIGRATE_ON_START=false: checking the schema; answering probes only until it is ready`.
The kernel repository's `docs/deployment/upgrades.md` has the Kubernetes
version, with a migration job and readiness on `/health/ready`.

## Step 6: Deploying

### One server behind a TLS proxy

The kernel speaks plain HTTP. On the internet, put a proxy that holds the TLS
certificate in front of it: Caddy, nginx, a cloud load balancer. The proxy
forwards to the kernel's port and adds `X-Forwarded-For` (the visitor's address)
and `X-Forwarded-Proto: https`. Then change three settings:

- `SITE_URL=https://` and your domain.
- Remove `COOKIE_SECURE`. The default, `always`, is right over HTTPS.
- Set `TRUSTED_PROXIES` to the address the kernel sees the proxy connect from,
  one address or a CIDR range, comma separated for more than one.

`TRUSTED_PROXIES` is unset by default, and then the kernel trusts no forwarding
header: the address that connected is the client. Behind a proxy that address is
the proxy's, so every visitor would share one rate limit, and the audit log
would name the proxy. Set it, and the kernel takes the client address from
`X-Forwarded-For`, but only when the request came from a listed address. It
believes `X-Forwarded-Proto` only from there too, and that is what turns on the
`Strict-Transport-Security` header. In a test, `TRUSTED_PROXIES` was set to a
range that left out the Docker gateway, the address the kernel saw requests come
from, and no HSTS header came back. A range wider than your proxies lets a
client choose its own address. A malformed entry stops the kernel at start.

Keep `/health` off any proxy on the same host or in the same pod that does not
add `X-Forwarded-For`. A loopback caller that sends no forwarding header gets
the health details without a token.

The kernel sends a strict Content Security Policy on every page, with no inline
scripts. Leave it as it is. `CSP_REPORT_ONLY` and `CSP_REPORT_URI` let you watch
a change before it blocks anything.

Every response refuses to be framed (`X-Frame-Options: DENY` and
`frame-ancestors 'none'`) except one: `/_theme/preview`, a blog's front page
drawn with its owner's unsaved theme settings. It is sent with
`X-Frame-Options: SAMEORIGIN` and `frame-ancestors 'self'`, so the customise
screen can show it in a frame on the same host. Only that blog's owner or a
network administrator gets it (anyone else gets 403), sent with
`Cache-Control: no-store, private`. No setting, header or plugin can extend
this to another route. In report only mode the policy keeps your
`report-uri`, and `X-Frame-Options` is what enforces framing.

### More than one server

Two kernels pointed at the same Postgres, the same Redis and the same shared
directory are one site. Put a load balancer in front. You need no sticky
sessions, because sessions are in Redis. What else they share:

- **Files.** `UPLOADS_DIR` on a directory every server mounts read-write (NFS,
  EFS, a `ReadWriteMany` volume), or uploads in an S3 bucket with
  `FILE_STORAGE=s3`.
- **The search index.** By default it is written under the first `STATIC_DIR`
  entry (Part 2). Set `PAGEFIND_OUTPUT_DIR` to a directory on the shared mount,
  so the index one server builds is the one every server serves.
- **Cron.** Every server's built-in scheduler takes the same Redis lock, so a run
  happens once. You need no cron container.

A change on one server reaches the others' caches within about 250 ms, and rate
limits count across all of them. Enabling a plugin needs a restart of every
server, one at a time. The kernel repository's `docker-compose.cluster.yml` runs
two kernels behind HAProxy on port 8095, and `docs/deployment/multi-server.md`
covers the rest.

Before you trust a cluster with traffic, load it: `trovato generate` writes a
synthetic site into an empty database, and the kernel repository's
`benchmarks/load-test` drives requests at it.

### When an address changes

When an item's address changes, the old one is still in search engines, in
mail and in other people's pages. On this kernel, changing an alias does not
leave a redirect behind: the old address answers 404. (Part 7's 308 was a
different case: the English alias still existed, and the kernel sent the
Italian request to the item's new Italian alias.) You add the redirect
yourself. Try it on the conference from Part 1:

1. Go to **Structure > URL aliases** (`/admin/structure/aliases`), type
   `wasmcon` in **Alias or source contains** and click **Filter**.
2. Click **Edit /conferences/wasmcon-online-2027**, change **Alias path** to
   `/conferences/wasmcon-2027`, and click **Save changes**.
3. `/conferences/wasmcon-online-2027` now answers 404.
4. Go to **Configuration > Redirects** (`/admin/config/redirects`) and click
   **Add redirect**. Set **Source path** to `/conferences/wasmcon-online-2027`
   and **Destination** to `/conferences/wasmcon-2027`. Leave **Redirect type** at
   `301 Moved Permanently` and **Language** blank, which matches every language.
   Click **Create redirect**.

![The add redirect form for the old WasmCon address](images/part-08/redirect-add.png)

```bash
curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' \
  http://localhost:3000/conferences/wasmcon-online-2027
```

```text
301 http://localhost:3000/conferences/wasmcon-2027
```

The redirect works at once, on every server. Do the same whenever you change an
alias, on the aliases screen or in an item's **URL Alias** field. The
**Redirects** list also holds the redirects the kernel made for the gathers
Ritrovo gave an alias in Part 2.

You will not always remember to do this at the moment an address changes.
**Reports > Page not found** (`/admin/reports/page-not-found`) lists every
address a visitor requested that the site answered 404 for, aggregated by
path and language, most frequent first, with the referring page that sent
them there. While the redirects plugin is on, each row has a **Create
redirect** link that opens the add form with the broken path already filled
in, so fixing a stale link a visitor actually hit takes the same two clicks
as the walkthrough above, starting from the report instead of from memory.
Its own settings screen, **Reports > Page not found > Settings**, holds how
long an entry is kept, how many rows it keeps at most, and a list of paths it
never bothers recording (the common scans for another CMS's admin and
install files, out of the box).

> **Do it this way.** Keep secrets in an env file outside the repository, each
> from `openssl rand -hex 32`, and put tokens on health and metrics
> ([Part 10: operations](part-10-best-practices.md#operations)). Behind TLS,
> leave `COOKIE_SECURE` at its default and set `TRUSTED_PROXIES` to the proxy
> only ([security](part-10-best-practices.md#security)). Clear caches after any
> write behind the kernel's back ([caching](part-10-best-practices.md#caching)).

[Part 9](part-09-ai-and-search.md) explains search, and sets AI up so it sends
nothing without a key and stays inside a budget on every role.
