# Trovato design: infrastructure

The kernel keeps no state of its own. Files live in a shared store, locks, caches and batch records live in Redis, and everything else lives in PostgreSQL, so any number of servers can run behind one load balancer and any one of them can die without losing work. This page covers files, cron and queues, caching, and the error, logging and health surfaces that operators watch. Search is in [search-architecture.md](search-architecture.md) and AI in [ai-integration.md](ai-integration.md).

## File handling

### What is stored

A `file_managed` row describes each uploaded file.

| Column | Type | Meaning |
|---|---|---|
| `id` | UUID | Primary key |
| `owner_id` | UUID | The user who uploaded it, a foreign key to `users` |
| `filename` | VARCHAR(255) | The name the uploader gave |
| `uri` | VARCHAR(512), unique | Where the bytes are, as `local://<key>` |
| `filemime` | VARCHAR(255) | The MIME type, checked at upload |
| `filesize` | BIGINT | Size in bytes |
| `status` | SMALLINT | 0 is temporary, 1 is permanent |
| `created`, `changed` | BIGINT | Unix timestamps |
| `media_id` | UUID, nullable | The media item the file belongs to. Null for a temporary upload and for a file whose media item is gone |
| `media_stage_id` | UUID, nullable | The stage a replaced file waits on. Null once it is Live |

A file belongs to one media item, its owner, and `item_reference` says which items use that media item. An item of the `media` type of earlier releases may show a file another media item owns; it references the owner, and holds the file too.

What an image shows is said by its media item, in its `alt` field, or by its `decorative` box. The file has no words of its own. An older release kept them in `file_managed.alt_text`, and a file's uses in a table `file_reference`; both are gone (BG15 part 6b).

### Storage backends

The `FileStorage` trait in `crates/kernel/src/file/storage.rs` has two implementations.

- `LocalFileStorage` writes to a directory (`UPLOADS_DIR`). It is the default, for one server or a shared volume.
- `S3FileStorage` writes to any S3 compatible store, through the `object_store` crate. `FILE_STORAGE=s3` selects it, and `S3_BUCKET`, `S3_REGION`, `S3_ENDPOINT`, `S3_PREFIX` and `S3_ALLOW_HTTP` configure it.

The trait covers `write`, `read`, `read_stream` (whole files or byte ranges, streamed), `delete`, `exists`, `public_url`, `scheme`, and the startup checks `check_usable` and `check_credentials`. A server proves it can write, read back and delete a file in the store when it starts. A definite failure such as a missing bucket stops the start. An unreachable store is logged and the server starts anyway, so a pod restarted during a store outage does not crash loop.

The URI scheme is `local://` with either backend. It names the site's file store, not the medium, so moving from a directory to a bucket (`trovato files migrate-to-s3`) rewrites nothing in the database.

### Upload flow

1. A multipart request arrives at `POST /file/upload`. The body limit is 10 MiB plus a small allowance for the form framing.
2. `FileService::validate_file` checks the size, the MIME type against an allowlist, the leading bytes against the declared type, and that the filename extension agrees with the content.
3. The bytes are written to storage and a `file_managed` row is created with `status = 0`.
4. When an item is saved, `content::media::adopt_files` gives every file it uses, that has none, a media item, and sets the file's `status` to 1, in the item's own transaction. It finds files named by a File field (an id) and files named inside any string as `local://` URIs or `/files/` URLs, including inside rich text (`content/file_refs.rs`). The item's `item_reference` rows, written in the same transaction, then name the files' media items.
5. Cron deletes temporary files older than 6 hours.

Deleting an item removes its `item_reference` rows. The file stays until someone deletes it in the media library, which removes the bytes first and the row after, so a row never outlives its access check.

### Serving

Every file goes through the kernel. `GET /files/{*path}` checks access first (`ItemService::file_access`): a file is served to an administrator or a holder of `access files` or `administer files`, and to anyone who may view a media item that holds it (`access::files`). That is a holder of `administer media`, `edit any media` or `access media overview`, whatever uses the file; the media item's author; and anyone who may view at least one item that uses the media item, by the item check itself, however many items use it. Its uploader may also open a file no content item uses. A denied file answers 404, so existence does not leak. Image style derivatives come from `GET /files/styles/{style}/{*path}` and are checked against their original.

- **The fast path.** `media_public_uses` in `item_aggregate` counts a media item's uses that open it to everybody: a published item on Live, in no group, of a type anonymous visitors may view, that names the file in a `File` field or in its text. When it is above zero, the file is on Live and the viewer holds `access content`, the file is served after one read by primary key. A count of zero decides nothing: the exact path below does. So a count that is too low costs a statement, and one that is too high would show a file it should not. Each counted row of `item_reference` therefore carries a marker, `public_use`, and the marker and the count change in one statement, with the row effects of the write that caused it. `trovato aggregates rebuild media_public_uses` counts again from the rows.
- Three things never take the fast path: a file with `media_stage_id` set; a use that names the media item itself, through a `RecordReference` (it is not counted); and a file whose media item is not on Live.
- **The exact path.** One statement reads the file and what its own row decides, and at most one more decides the rest. It reads the published uses first, by their index, then every other use, and stops at the first the viewer may see. When a plugin answers `tap_item_access`, the same statement returns the uses the plugins may decide, and they are asked about one at a time until one opens the file.
- An item that names the media item itself, through a `RecordReference`, opens the file only while the media item is published, on Live and in no group. An item that names the file, in a `File` field or in its text, opens it whatever the media item's status, because a file's own media item often starts unpublished.
- A file with no media item is an upload no item uses. It is served to its uploader.
- A file with `media_stage_id` set is served only while that stage exists, and only to a holder of `use stages` who passes the rule by the uses on that stage. This is asked before everything above, so `access files` or being a site's logo does not open it without `use stages`. Each item is judged by its version in the stage, its status and fields included. No use on Live opens the file. Nothing sets the column yet.
- An item may be given a file only by someone who may open it. A save keeps the files the version it continues already names. Naming a file's media item is not naming the file.
- A file belongs to one site and is a missing file on every other.
- A public answer carries the file's cache tag, `/files/{path}`, on the file and on each of its derivatives. Unpublishing or deleting a media item, deleting the file, and erasing the media item's author purge the tag at the edge.

### Listing

The media browser (`GET /api/v1/media/browse`) lists by the same rule as serving. A file administrator or an administrator lists every file. Anyone else lists the files they uploaded and the files of the media items they may view, by the items that use them on the stages the request reads: Live, or the session's stage with Live beneath it for a holder of `use stages`. "May view" is decided in SQL by the rule search uses, built once per request by `ItemService::media_viewer`: the stage list, the site rule from `access::sql` and the group predicate, so a file in a private group's item is listed only to those the group lets view it, a viewer without `access content` sees no published file through an item, and an author with `view own unpublished content` sees the files on their own drafts. When a plugin answers `tap_item_access`, the plugins are asked once per request about the rows they may decide among items that use a media item, as search asks them, and their answers go into the rule: a row a plugin denies is taken out, one a plugin grants is added. The count applies the same rule as the page; the two are separate reads, so a file added or removed between them can make them differ by that file.

Two cases differ from serving. When more rows than the plugin limit (1,000) are for the plugins to decide, the listing leaves all of those rows out, while serving still asks the plugins per file. A file its uploader may no longer open through any item is listed to them but not served: serving decides a referenced file by its items alone (D-29), and the listing shows a user their own uploads.

The uploads directory holds every original and every derivative in one tree, so no web server, CDN origin or proxy may serve it directly. A shared cache may keep only the responses the kernel marks `public`, which it does when an anonymous visitor would be allowed the same file. See [production-hosting.md](production-hosting.md) and [../deployment/cdn.md](../deployment/cdn.md).

## Cron, queues and batch records

### Cron

Cron runs on exactly one server at a time. `CronService` takes the Redis key `cron:lock` with `SET NX EX 300`, holding a value unique to the run. A heartbeat extends the lock every 60 seconds with a script that checks ownership first. Renewal stops after 15 minutes, so a stuck run cannot hold the lock forever and the next trigger proceeds. The lock is released with the same ownership check, so a slow run cannot delete a newer run's lock. A caller that finds the lock held gets a "skipped" answer.

Three things start a run, and the lock makes them safe together.

- The built-in scheduler, on by default every 300 seconds. The interval is the `cron_interval_secs` setting on the cron report at `/admin/reports/cron`, and a value of 0 turns the scheduler off. A scheduled run is skipped when any run finished less than an interval ago.
- `POST /cron/{key}`, where the key is the `CRON_KEY` setting, for an external scheduler.
- A resident queue runner, covered below, which drains queues but does not run the other tasks.

One run does these things, in order, each bounded to 150 seconds so one stuck task cannot starve the rest:

1. Delete temporary files, expired sessions and stale form state.
2. Check for updates, and prune verification tokens, password reset tokens and expired content locks.
3. Purge the mail outbox and prune the audit, system, tool invocation and security audit logs.
4. Backfill the accessibility scan.
5. Dispatch `tap_cron` to every plugin that implements it.
6. Drain the plugin queues and the kernel's embedding jobs, unless a resident runner in its own process has taken that over.
7. Prune search analytics, once a day across all servers.
8. Rebuild or update the static search index when the `trovato_search` plugin is enabled.

### The plugin queue

Plugins enqueue work with the `queue` host interface (`push`, and `enqueue` with options) and process it in `tap_queue_worker`, which `tap_queue_info` describes. The queue is the `plugin_queue` table in PostgreSQL. Each row carries the plugin, a queue name, a JSON payload, a priority, an attempt count, a limit of five attempts, the time of the next attempt, a claim lease and a status.

The drain claims rows with `FOR UPDATE SKIP LOCKED`, highest priority first. A claim lasts 300 seconds, so a crashed worker's job becomes claimable again. A failed job is retried with exponential backoff from 60 seconds, capped at one hour. A job that reaches its attempt limit is dead lettered, and an administrator lists, requeues or deletes dead jobs through `/api/v1/queue/dlq`. One plugin gets at most 100 jobs per cycle and at most 4 workers at once, so a plugin that floods its queue cannot starve another. A drain pass starts no new batch after 60 seconds.

A site can switch on a resident queue runner, from the cron report or with `trovato queue-runner enable`. It drains on its own cadence for lower latency, and while it runs, cron leaves draining to it. The contract for plugin authors is in [../plugin-queue.md](../plugin-queue.md).

### Batch records

`BatchService` keeps a record of a long running operation in Redis: its type, parameters, status, progress, result and error. `POST /api/v1/batch` creates one, `GET /api/v1/batch/{id}` reports progress, `POST /api/v1/batch/{id}/cancel` cancels it and `DELETE /api/v1/batch/{id}` removes it. A record belongs to its creator. Another non-administrator gets 404, so identifiers cannot be probed. The kernel runs no batch work of its own. The endpoints hold the record that the code doing the work updates.

## Caching

Two mechanisms work together, and each solves a different problem.

### The shared cache

`CacheLayer` (`crates/kernel/src/cache/mod.rs`) stores values in Redis. There is no in-process tier in front of it, so a value invalidated by one server is gone for all of them at once. A value is written with `SETEX`, a TTL (300 seconds when none is given) and a list of tags. Each tag is a Redis set, `tag:{name}`, holding the keys that carry it.

Invalidating a tag runs one Lua script that reads the set, deletes every key in it and deletes the set, atomically in one round trip. `invalidate` removes one key. If Redis cannot be reached, a read is a miss and a write is skipped, with a log line.

What lives here today: values a plugin stores through the `cache-api` host interface (keys are namespaced `plugin:{name}:{bin}:{key}`, and so are its tags), the search settings, cached query expansions, and group grants.

`CacheLayer::stage_key` and `tenant_stage_key` build keys prefixed `st:{stage}:` or `t:{tenant}:` for content that is not on the live stage of the default tenant, and `invalidate_stage` deletes every `st:{stage}:*` key with `SCAN` and `DEL` when a stage is published or discarded.

### In-process caches and generations

Services that read rarely changing database data keep a copy in memory (items, users, permissions, content types, categories, gather definitions, menus, text formats, themes, redirects, languages and more). A write clears its own server's copy and adds one to that kind's counter in the Redis hash `cache:gen`. Every server polls the hash every 250 milliseconds and clears a kind whose counter changed. The poll also reads an epoch and the Redis run and replication ids, so a Redis that restarted or failed over clears every kind.

The guarantee is that after a write commits every server stops serving the old value within a poll interval while Redis is reachable. The time to live on each cache bounds staleness when Redis is not. `trovato cache clear` bumps every kind from the command line, and every command that writes behind the servers' backs ends with it. [cache-invalidation.md](cache-invalidation.md) states the bounds in full.

### Edge caching

An anonymous HTML response can carry `Cache-Control: public` and the tags it was built from, so a CDN caches it and knows what to drop. A write adds tags to a pending set after it commits, and a background drain sends them in one `tap_cache_purge` dispatch to each enabled purge plugin. A plugin that fails keeps its own backlog and gets it again on the next drain. See [../deployment/cdn.md](../deployment/cdn.md).

## Errors, logging, metrics and health

### Errors

Each subsystem has its own `thiserror` enum, for example `PluginError` for loading and running plugins. HTTP handlers return `AppError`, which maps each variant to a status code and to the themed error page or a JSON body. `anyhow` carries context inside services and in the binary. A plugin trap, a missing export, a memory protocol violation and a timeout come back as errors from the dispatcher, are logged with the plugin and tap that caused them, and never take the kernel down.

### Logging and tracing

The kernel logs through `tracing`. Every request is a span named for its method and route template, with child spans for database statements, Redis cache calls, plugin taps, host calls, gathers and template renders. Queue jobs are root spans of their own. Trace export and the local viewer are described in [../tracing.md](../tracing.md) and [tracing-and-performance-tests.md](tracing-and-performance-tests.md).

### Metrics

`GET /metrics` serves the Prometheus text format. It answers an operator only: a bearer `METRICS_TOKEN`, or a loopback peer that is not a proxy. Anyone else gets 404. The series include request counts and durations by route, tap duration by plugin and tap, database query duration, cache hits, misses and sets by cache name, database pool size, idle, active and maximum connections, active connections, queries per request, file uploads and bytes, permission load failures, and circuit breaker state for AI and mail.

### Health

| Route | Meaning |
|---|---|
| `/health/live` | The process answers. It checks nothing, so a database blip never makes an orchestrator restart a pod |
| `/health/ready` | PostgreSQL and Redis answer and the server is not draining |
| `/health` | 200 when PostgreSQL and Redis answer, 503 otherwise |

The two dependencies are checked at most once a second per process. An anonymous caller gets the status word only. Pool statistics and the services report go to a loopback caller or the holder of `HEALTH_TOKEN`. While a server waits for its schema (`MIGRATE_ON_START=false`), a probe-only router answers `live` and returns 503 for the others. See [upgrades-and-probes.md](upgrades-and-probes.md).
