# Running Trovato on more than one server

Trovato runs the same way on one server or many. Nothing switches a site into
a cluster mode: two kernels pointed at the same Postgres, the same Redis and
the same shared directory behave as one site behind a load balancer, with no
sticky sessions. A single server needs none of this and none of its settings.

## What the servers share

| What | Why | Setting |
|---|---|---|
| One Postgres | All content, configuration, users, plugin status and the cron lock | `DATABASE_URL`, the same on every server |
| One Redis | Sessions, rate limit counters, the shared cache, queues, cron locks and the cache generations | `REDIS_URL`, the same on every server |
| One file store | Uploads and their image derivatives | `UPLOADS_DIR` on the shared directory, or an S3 bucket: `FILE_STORAGE=s3` and the `S3_*` settings, the same on every server |
| One shared directory | The Pagefind index, and uploads when they are not in a bucket | `DATA_DIR` on the shared directory, or `PAGEFIND_OUTPUT_DIR` (and `UPLOADS_DIR`) pointing into it |

The shared directory is a filesystem every server mounts read-write: a
Kubernetes `PersistentVolumeClaim` with access mode `ReadWriteMany`, an NFS
export, or Amazon EFS. Mount the volume one level above the directories
Trovato writes, for example at `/shared`, and set one directory:

```sh
DATA_DIR=/shared
```

That puts uploads in `/shared/uploads` and the index in `/shared/pagefind`. To
place them separately, set:

```sh
UPLOADS_DIR=/shared/uploads
PAGEFIND_OUTPUT_DIR=/shared/pagefind
```

Each server checks the uploads directory when it starts: it writes, reads back
and deletes a uniquely named file there, and refuses to start, naming the
directory, if it cannot. A broken mount fails the deploy, not the first
upload.

The published image runs as user 10001, so the shared directory has to be that
user's. A new Docker volume on `/shared` or `/data` is. For any other, and for one
that servers running as root have written, see
[the user the container runs as](container-user.md), which also has the order for
changing over [with servers running](container-user.md#with-servers-running).

Commands need the same storage settings as the servers: `trovato user
replay-erasures` deletes files. Each server records its store as it starts, and
a process set to another kind of store, or another bucket or prefix, removes no
files and logs that it is "not set to the file store the site's servers use".
Two directories cannot be told apart that way. "files to erase are not in this
store" in a log means that the directory is not the one the files were uploaded
to, or that they were already gone; they stay queued.

### Uploads in an S3 bucket

Instead of the shared directory, uploads and their image derivatives can live
in any S3 compatible bucket (AWS S3, MinIO, or another provider's S3 API):

```sh
FILE_STORAGE=s3
S3_BUCKET=example-files
S3_REGION=eu-south-1
# S3_ENDPOINT=http://minio:9000 and S3_ALLOW_HTTP=true for a local MinIO
```

Every server reads and writes the same objects, so a derivative one server
made is served by all of them, and only the Pagefind index still needs the
shared directory. Files are still served only through the kernel's `/files/`
routes, which check access first: keep the bucket private. Each server checks
the bucket when it starts (writes, reads back and deletes a uniquely named
object). It refuses to start, naming the bucket, on a definite answer (no
such bucket, access denied, wrong region); a store that does not answer is
logged and the server starts, so check the status report after a rollout. An existing
directory is copied in with `trovato files migrate-to-s3`
([command line reference](../cli-reference.md#trovato-files-migrate-to-s3)).
The design is [docs/design/production-hosting.md](../design/production-hosting.md).

A site ported from another CMS, rather than moved between Trovato's own
stores, copies its files into the bucket before `trovato import` runs, and
every one of them is served to anyone until it has a `file` record. Set
`SERVE_UNMANAGED_FILES=false` until the import finishes: `/files/` and a
derivative then refuse a path with no `file_managed` row instead of falling
back to serving it. See [INSTALL.md](../../INSTALL.md) and
[docs/design/production-hosting.md](../design/production-hosting.md).

Each server's built-in cron scheduler (`cron_interval_secs` in site settings,
default 300 seconds) calls cron on its own cadence, and an external caller to
`/cron/{key}` may still poke any server at any time — every one of them, the
scheduler included, takes the same Redis lock before running, so a scheduled
run on one server and an external poke to another, landing in the same
window, never both run; the second is told another instance already is. A
scheduler also skips its turn when cron finished anywhere less than an interval
ago, so several servers together run cron about once per interval, not once
each. No cron sidecar is needed on any server.

In `host` mode the rotation that makes background claims take turns across sites lives in
Postgres (the `background_turn` table, one row per queue, timers, mail and
messages), read and advanced by the claim's own statement, so every server
sees the same turn and nothing is kept per server. The sites `tap_cron` visits
first on the next tick are in Redis (`cron:tap_cron_resume`).

The Pagefind index is rebuilt by whichever server's cron run takes the lock.
The kernel writes it itself, in Pagefind 1.3.0's format, so no `pagefind`
binary is needed on any server or in the image. It builds the new index in a
directory beside `PAGEFIND_OUTPUT_DIR` (the parent must be writable), then
moves its files into `PAGEFIND_OUTPUT_DIR` one by one: the new index files,
whose names are content hashes and so never overwrite a file a reader is
using, then `pagefind-entry.json` last, with a rename. A browser that loaded
the previous index keeps finding its files, because a file the new index no
longer uses is deleted only after 24 hours. Every server serves
`/static/pagefind/` from that directory. Only renames of single files within
`PAGEFIND_OUTPUT_DIR` need to be atomic; when the build directory is on a
different filesystem, each file is copied to a temporary name there first.

Everything else every server needs is in the image: plugins, templates and
static files. Give every server the same image and the same environment.

## What the image carries

The published image, `ghcr.io/jeremyandrews/trovato`, holds under `/app`:

- `trovato`, the kernel, which the image runs.
- `plugins/`, one directory per stock plugin, each with its module, its
  `.info.toml` and any migrations and assets. Among them is
  `trovato_field_access_ref`, the reference `tap_field_access` plugin. It ships
  disabled. `trovato plugin enable trovato_field_access_ref`, run in a pod of
  its own as [a command](#running-a-command) is, or the admin plugins page,
  records it as enabled,
  and every server loads it on its next restart, so restart them one at a time
  as [the enabled plugin set](#what-stays-per-server-on-purpose) describes. Its
  rules come from its `field_rules` variable
  ([its README](../../plugins/trovato_field_access_ref/README.md)), so a site
  can have field level access rules without building a plugin of its own.
  `trovato_mail_postmark`, also disabled, sends mail through Postmark
  ([Mail through a plugin](mail-slot.md)).
- `templates/` and `static/`.

MCP needs no process of its own: the `trovato` server answers it at `/mcp`, over HTTP, to a client holding an API token (`docs/mcp.md`). Sessions are kept in Redis, so any server answers any request, and a proxy in front must forward `/mcp` unbuffered, with its `Authorization` header.

## Running a command

A `trovato` command (`plugin enable`, `config import`, `user reset-password`)
is a kernel of its own, so run it in a pod of its own from the same image and
environment, never with `kubectl exec` in a server: in a server's container it
takes its memory from that server's limit, and a server that has worked for a
while has too little left for both. Its changes reach the servers the way a
write on one server reaches the others (the next section): it writes to
PostgreSQL, S3 and Redis, and adds to the cache counters, and it needs nothing
of a server's own disk. On AWS, `deploy/aws/scripts/work-pod.sh SITE run
ARGUMENTS` makes that pod from the site's Deployment and removes it after
([deploy/aws/README.md](../../deploy/aws/README.md#running-a-command-on-a-site)).
Elsewhere, a Job or a pod with the servers' pod spec, without their probes and
labels, does the same.

## How a change on one server reaches the others

Each server keeps a few caches in its own memory: permissions, users, items,
field access answers, content types, categories, gather queries, redirects,
interface translations and config menus. A write clears its own server's copy
at once and adds one to that cache's counter in the Redis hash `cache:gen`.
Every server reads the hash every 250 ms and clears any cache whose counter
changed. So a role revoked, a user blocked or an item edited on one server
holds on every server within about 250 ms, plus the request that was already
running.

A write that does not go through a server (SQL run by hand, a restore, a
script) bumps nothing, so servers keep serving their cached copies until each
cache's time limit (`CACHE_TTL`, and five minutes for users, items and
categories). To have them serve it at once, without a restart:

```sh
trovato cache clear                 # every kind
trovato cache clear --kind items    # or only the ones the write touched
```

It runs anywhere with the site's `REDIS_URL`, and returns once every server
has had time to clear (one second) ([command line reference](../cli-reference.md#trovato-cache-clear)).
`trovato config import` and the other commands that write end with the same
clear.

If Redis cannot be read, each server logs one warning and its caches fall back
to their own time limits until Redis answers again. A write whose bump could
not reach Redis is remembered by its server and sent as soon as Redis answers.
When Redis restarts, fails over to a replica, or loses the hash, every server
clears everything once on its next poll: the hash carries a random epoch and
each poll also reads Redis's `run_id` and `master_replid`, so a counter that
went backwards and came back to a value a server had seen is not mistaken for
no change. Allow `INFO` for the site's Redis user: without it a failover that
lost bumps goes unnoticed until the caches' time limits. The
bound, and the model and tests that check it, are in
[cache invalidation](../design/cache-invalidation.md). Sessions live in Redis
too, so a Redis that loses its data logs everyone out.

A server needs no restart when Postgres or Redis goes away and comes back, or
fails over. Connections to both are replaced after 30 minutes at the latest,
and after 10 minutes unused, so none outlives the server it was opened to for
long. A Redis connection whose server has become a replica (it refuses writes
with `READONLY`) is replaced at once. While either is away, requests that
need it fail and the rest are served.

Rate limits are counted in Redis: logins, the API, chat, the assistant, and
each AI provider's requests per minute. A limit applies to the site, not to
each server. In `host` mode each site's own request and write budget is
counted there too, under `rate:site:<site id>` and `rate:site_writes:<site
id>`, each expiring with its minute.

In `host` mode each server also counts, per site, the requests and writes
those budgets refuse, the requests the per address limit refuses on the
site's host, and the redirect and alias cache entries skipped because the
site holds its share. It keeps the counts in memory and adds them to Redis
once a minute, into one hash per hour: `limit_events:<hour>`, the hour the
events happened in, as Unix seconds divided by 3,600, with a field `<site id>:<kind>` per site and
kind (`requests`, `writes`, `ip`, `redirect_cache`, `alias_cache`). Every
server adds into the same hash, so the counts are the network's; each hash
expires nine days after its hour began. Counts are written at least once: a
flush whose reply is lost after Redis applied it is written again, so such a
minute can count twice. The network administrator's report
reads the last seven days of them (see
[hosted tenancy](hosted-tenancy.md#when-a-site-keeps-hitting-its-limit)). A
server that stops loses at most its last minute of counts; one that cannot
reach Redis keeps them for its next try.

The cache shares themselves are per server: each server's redirect and alias
caches are its own, so a share bounds what one site holds on each server, and
the report's fill column is the server that rendered the page.

## What stays per server, on purpose

**AI circuit breakers.** Each server has its own breaker for each kind of AI
request. A provider that starts failing opens the breaker on each server after
that server has seen enough failures, so with several servers a few more
requests fail before every breaker opens. Sharing them would put a Redis round
trip in front of every AI call to save those few requests.

**The enabled plugin set.** A server loads the enabled plugins once, when it
starts. Enabling or disabling a plugin, on the admin page or with
`trovato plugin enable` or `disable`, changes only the stored status. The
admin page says so, and marks each plugin whose change is still waiting.

To apply it, restart every server, one at a time:

1. Make the change on any server.
2. Restart one server and wait until `/health/ready` answers 200 and the load
   balancer sends it traffic again.
3. Repeat for each of the others.

Until the last one restarts, servers disagree about that plugin: its routes,
menus and taps exist on some and not others. Keep the window short.

A plugin's `tap_install` runs once per site, not once per server: the first
server to start after the plugin is enabled claims it in `plugin_status`
before running it, and the others skip it.

## Behind a CDN

The edge cache purge drain (B303) runs on every server; each one dispatches
its own pending tags once a second to whichever purge plugin is enabled, so
no coordination between servers is needed. See
[docs/deployment/cdn.md](cdn.md).

The shared page cache (`PAGE_CACHE_TTL`, off by default) keeps its pages and
tag versions in the same Redis, so a write on one server evicts the page on
all of them; the same drain applies it, so a stale page lives about one second
after a write. See the "Page cache" section of [docs/deployment/cdn.md](cdn.md).

## Testing it locally

The repository has a two server harness: two kernels from one image behind
HAProxy with round robin and no stickiness, one Postgres, one Redis and one
shared volume.

```sh
docker compose -f docker-compose.cluster.yml up -d --build
TROVATO_CLUSTER_URL=http://localhost:8095 \
  cargo test -p trovato-kernel --test cluster_test -- --test-threads=1
docker compose -f docker-compose.cluster.yml down -v
```

The proxy listens on port 8095 and Postgres on 25432 (`CLUSTER_PROXY_PORT` and
`CLUSTER_PG_PORT` change them). A request with the header `X-Trovato-Node: a`
or `b` goes to that server, and every response names the server that answered
in `X-Trovato-Served-By`. Without `TROVATO_CLUSTER_URL` the cluster tests skip
themselves, so `cargo test --all` does not need the harness. CI runs it in the
`cluster` job. One test stops Postgres, then Redis, for five seconds
under load and checks that both servers serve again without a restart; another
checks that users, roles, items and content types changed on one server are
seen on the other at once.


## Turning AI off

Set `TROVATO_AI` identically on every kernel and MCP process, since each reads it once at startup. The site settings that `trovato ai off` and `trovato ai on` write reach every node through the same cache invalidation as other site configuration, and each node also rereads them every second, so a change takes effect cluster wide within about a second even if a notification is lost. The levels, their precedence, what users see and how to backfill embeddings are described in [Turning AI off](../design/ai-integration.md#turning-ai-off).
