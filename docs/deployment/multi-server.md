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
| One shared directory | The Pagefind index, and uploads when they are not in a bucket | `PAGEFIND_OUTPUT_DIR` (and `UPLOADS_DIR`) pointing into it |

The shared directory is a filesystem every server mounts read-write: a
Kubernetes `PersistentVolumeClaim` with access mode `ReadWriteMany`, an NFS
export, or Amazon EFS. Mount the volume one level above the directories
Trovato writes, for example at `/shared`, and set:

```sh
UPLOADS_DIR=/shared/uploads
PAGEFIND_OUTPUT_DIR=/shared/pagefind
```

Each server checks the uploads directory when it starts: it writes, reads back
and deletes a uniquely named file there, and refuses to start, naming the
directory, if it cannot. A broken mount fails the deploy, not the first
upload.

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
  disabled. `kubectl exec deploy/trovato -- /app/trovato plugin enable
  trovato_field_access_ref` (or the admin plugins page) records it as enabled,
  and every server loads it on its next restart, so restart them one at a time
  as [the enabled plugin set](#what-stays-per-server-on-purpose) describes. Its
  rules come from its `field_rules` variable
  ([its README](../../plugins/trovato_field_access_ref/README.md)), so a site
  can have field level access rules without building a plugin of its own.
- `trovato-mcp`, the MCP server: it gives an AI client the site's content as
  the account behind an API token. It talks to its client over standard input
  and output and has no network listener, so it runs inside a serving pod,
  where the pod's environment already names the database, Redis and the
  plugin and template directories.
- `templates/` and `static/`.

To run `trovato-mcp`, make an API token at `/user/tokens` as the account the
client should act as (never an administrator), put it in a Kubernetes Secret
mounted into the pod as a file (`/etc/trovato-mcp/token` below), and have the
MCP client start this command:

```sh
kubectl exec -i deploy/trovato -- /app/trovato-mcp --token-file /etc/trovato-mcp/token
```

`-i` keeps standard input open, which is the MCP transport; leave out `-t`,
since a terminal would corrupt it. The server logs to standard error. Read the
token from a file rather than passing `--token`, which shows in the process
list, or setting `TROVATO_API_TOKEN` in the Deployment, which every process in
the pod would see.

Whoever holds the Kubernetes credentials the MCP client launches `kubectl`
with can run any command in the serving pod, not only `/app/trovato-mcp`:
`pods/exec` does not restrict the command. That reaches the token file and
the database and Redis settings in the pod's environment. The API token
limits what the MCP server does, not what those credentials can do, so give
them only to an operator who is already trusted with a shell in the pod, and
scope their role to `pods/exec` on the Trovato Deployment's pods in its
namespace.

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

Rate limits are counted in Redis: logins, the API, chat, the assistant, and
each AI provider's requests per minute. A limit applies to the site, not to
each server.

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
`cluster` job.


## Turning AI off

Set `TROVATO_AI=off` on every kernel and MCP process for an operator restriction. Restart those processes to apply it. Unset or `on` allows site settings to control AI. For a selective restriction use `TROVATO_AI=off:generation,assistant`.

Run `trovato ai off --reason "Incident investigation"` for an emergency stop across the site. Add `--feature search` to stop one feature. The feature names are `visitor_chat`, `assistant`, `generation`, `search` and `external_agents`. Operator restrictions take precedence over the emergency setting, which takes precedence over individual feature settings. Inspect the result with `trovato ai status`. Clear the emergency setting with `trovato ai on` or clear one feature setting with `trovato ai on --feature search`.

Chat and Assistant return HTTP 503 with “AI is turned off on this site.” A running chat stream closes with the same message. Search uses keywords and embedding work can resume later. Switching off preserves embeddings, conversations, usage records and queued jobs. After enabling search, submit an authenticated `POST /admin/embed/backfill?limit=100` with an admin CSRF token to enqueue a batch of missing embeddings.

Global restrictions stop requests through Trovato's AI interfaces and generic plugin HTTP to configured provider hosts. A feature restriction applies only to its AI interface. Connectivity probes and generic HTTP remain available under feature restrictions. Ordinary integrations can still contact other hosts. Trovato cannot see whether a third party forwards requests to an AI provider. Use network egress controls when that boundary matters.
