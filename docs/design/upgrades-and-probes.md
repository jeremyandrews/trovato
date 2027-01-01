# Upgrades With No Downtime: Migrations, Probes and Draining

**Status:** Design, built in BG10 (`bg10-safe-migrations`).
**Read against:** `origin/main` at `4ec50e1`.

## Goal

Trovato upgrades on Kubernetes with no downtime. Schema migrations run as their
own step before new pods start. Every migration keeps the previous release
working, so a rollback is just redeploying the previous image. Pods expose
separate liveness and readiness probes and drain cleanly on shutdown. A single
server install keeps working exactly as it does today.

## What `main` does today (rechecked)

Each fact in the brief was checked against `4ec50e1`:

1. `AppState::new` runs kernel migrations on every boot
   (`crates/kernel/src/state.rs:341`, `db::run_migrations`, which wraps
   `sqlx::migrate!("./migrations")` in `crates/kernel/src/db.rs`). Plugin
   migrations follow at `state.rs:546-557` (`plugin/migration.rs`). The
   `plugin`, `config` and `user` subcommands also migrate at start
   (`main.rs:586, 625, 705`). There is no `trovato migrate`. The subcommands are
   `serve`, `plugin new|list|install|migrate|enable|disable`,
   `config export|import [--dry-run]` and
   `user reset-password|role-add|role-remove|roles` (`main.rs:77-178`).
2. **Locking, checked in the source, not assumed.** sqlx 0.9.1's
   `Migrator::run` takes a Postgres **session** advisory lock
   (`pg_advisory_lock`, key derived from the database name) for the kernel
   migrations (`sqlx-core-0.9.1/src/migrate/migrator.rs:236`,
   `sqlx-postgres-0.9.1/src/migrate.rs:186`). Two caveats matter:
   - the lock is taken on a connection checked out of *our pool*. If a
     migration fails, `run` returns before `unlock`. That connection goes back
     to the pool still holding the session lock, and every later migrator
     blocks until the pool recycles it;
   - **plugin migrations take no lock at all.** Two processes both read
     `plugin_migration`, both find the same pending files, and the second fails
     on the duplicate `CREATE TABLE` or on the `(plugin, migration)` primary key.
3. sqlx refuses a database that holds applied migrations the binary does not
   know (`MigrateError::VersionMissing`, `validate_applied_migrations`). So an
   older binary started on a newer schema exits at boot, and a rollback fails
   today.
4. Migrations only move forward (`ROADMAP.md:191` "Migration rollback";
   `docs/BACKLOG.md` BL-80, open). Nothing says a migration must keep the
   previous release working.
5. `/health` (`routes/health.rs`) runs `SELECT 1` and a Redis `PING`, answers
   200 or 503, and returns **pool statistics and the full services and
   circuit breaker report to every caller, anonymous included**. It sits inside
   the whole middleware stack, so every probe uses the visitor `page` rate-limit
   bucket for its IP, and every call runs both checks plus a second pair inside
   `health_report`, with no caching. There is no liveness/readiness split.
6. SIGTERM and SIGINT trigger axum's `with_graceful_shutdown` (`main.rs:512`,
   `544-569`). Nothing waits before the listener closes, and the process never
   reports itself not ready before it closes.
7. `Dockerfile` uses `HEALTHCHECK curl -f /health` and `CMD ["./trovato"]`. The
   tree has no Kubernetes manifests. Rolling restarts are described by hand in
   `docs/deployment/multi-server.md:76-81`.

BG4 (`docs/design/hosted-tenancy.md`) has not merged host resolution:
`middleware/tenant.rs` has no host mode. There is nothing to exempt the probes
from yet. This design gives BG4 one function to exempt them with
(`routes::health::is_probe_path`).

## Decisions

### 1. `trovato migrate`

```
trovato migrate              # apply pending kernel then plugin migrations
trovato migrate --status     # list applied, pending and unknown (newer) migrations
trovato migrate --dry-run    # list what would be applied; change nothing
          [--lock-timeout <SECONDS>]   # default 1, 0 = wait forever
          [--lock-attempts <N>]        # default 20
          [--retry-backoff-ms <MS>]    # default 100
```

- **One lock for the whole run.** The command opens one dedicated connection
  (not a pooled one) and takes the advisory lock `MIGRATE_LOCK_KEY`, a fixed key of
  our own, separate from sqlx's key. It waits by polling
  `pg_try_advisory_lock` every 250 ms, not by blocking in `pg_advisory_lock`: a
  backend blocked there holds a snapshot, and a `CREATE INDEX CONCURRENTLY` in
  the holder waits for every older snapshot, so the two would deadlock. sqlx
  still takes its own key inside, so a binary from before this change (which
  blocks on sqlx's key) can, for that first upgrade only, collide the same way
  with a concurrent index build; the Job's retry recovers it. Kernel migrations
  (sqlx's `run_direct` on that same connection, with `ignore_missing` set once
  our own check has vetted the unknown ones), then plugin migrations in
  dependency order, all run on that connection. Then the lock is released and
  the connection closed. If anything fails, the connection is dropped, Postgres
  ends the session, and the lock goes with it. A failed run can never leave a
  lock behind in a pool. This fixes caveat 2a.
- **Safe from several places at once.** A second process waits for the lock.
  Once it gets the lock it finds nothing pending and exits 0. Each migration is
  applied exactly once.
- **Idempotent.** Running it on an up-to-date database does nothing and exits 0.
- **Nonzero exit on any failure**: connection, lock, a failed migration, an
  edited applied migration (checksum mismatch), a dirty migration, or an
  unknown applied migration marked incompatible (see 3).
- **One statement of a plugin's migration has a time limit** as well:
  `PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS`, 30 minutes by default (B365). A
  kernel migration has none.
- **`lock_timeout` covers migration statements, not the wait for the lock.**
  Our lock is polled with `pg_try_advisory_lock`, which never waits, so a
  second run waits for the first whatever the timeout. The timeout
  limits how long a migration's DDL can sit in the lock queue on a busy table.
  Without it, an `ALTER TABLE` waiting behind a long read blocks every later
  read of that table, which takes the site down. The default is one second, so
  that is the longest any query queues behind a migration waiting for its
  lock. A migration may let one statement wait longer where its lock stops no
  read or write, as an `ANALYZE` of a table that an autovacuum is likely to
  hold does. The timeout bounds the wait, not the hold: once a statement has
  its lock, the table waits for the rest of its transaction (a plugin's pending files share
  one), so the work done under an exclusive lock must be short, and a backfill
  is a batched job rather than part of the migration. On timeout the
  statement's transaction rolls back and it is tried again in a fresh one, up
  to `--lock-attempts` (20) tries in all for each kernel file or plugin, after
  a random wait (full jitter) below a ceiling that starts at
  `--retry-backoff-ms` (100 ms), doubles each try and is capped at 5 s. The
  retry covers kernel and plugin migrations, from `trovato migrate` and from
  the migrations a server runs at start. A file that is out of attempts fails
  the run, naming the table it waited for and the backend holding it, as
  `pg_blocking_pids` showed them from a second connection during the wait (the
  lock timeout error names neither). That connection looks four times per lock
  timeout, at least once a second, and not at all when there is no timeout. The
  holder's query is cut at its first literal value, which can be a secret, and
  when the connection cannot be made the error is the timeout alone. Nothing of
  that file is recorded, and the Job's `backoffLimit` is the last backstop.
  A `-- no-transaction` migration runs with the timeout cleared, and only that
  file: each pending kernel migration runs on its own, and a plugin's such
  file splits its transaction in two, with what came before it committed and
  recorded first. It has no statement time limit either.
- **Which plugins.** The same set `serve` would run: plugins enabled in
  `plugin_status`, plus discovered plugins not yet in `plugin_status` that
  `serve` would auto-enable (`default_enabled`, not in `DISABLED_PLUGINS`). The
  command does not write `plugin_status`. `serve` still does that at boot, as
  today.
- **Redis is not needed.** The Job only talks to Postgres.
- `--status` and `--dry-run` exit 0 when the report could be read, whatever it
  says. They take no lock and write nothing, so they can never block a running
  migration.

The existing `trovato plugin install` and `trovato plugin migrate` run their
plugin migrations under the same lock, with the same incompatible check.
`db::run_migrations`, which the tests call, takes it too.

### 2. Boot: `MIGRATE_ON_START`

`MIGRATE_ON_START` (default `true`) decides whether `serve` and the other
subcommands migrate at start.

- **`true` (default, single server): nothing changes.** `serve` migrates kernel
  and plugin migrations where it always has, now under the lock. One deliberate
  difference: an applied migration the binary does not know, but which is not
  marked incompatible, is accepted instead of refused (sqlx `ignore_missing`,
  gated on our own check). That only changes a case that used to exit at boot.
  It is what lets a single server roll back by reinstalling the previous binary.
- **`false` (hosted): `serve` never changes the schema.** Before building the
  application it reads the schema state (`migrate::read_report`). If anything it
  needs is pending (kernel or enabled-plugin migrations), or Postgres cannot be
  reached yet, it does not exit, so there is no crash loop. It binds the port and
  serves only the three probes: live 200, ready 503, `/health` 503. It checks
  again every 2 seconds. When the schema is ready it builds the full
  application while the probe server keeps answering, then hands the socket
  over (bounded at 2 seconds, so a half-sent request cannot hold it). In this
  mode the signal is listened for once, from the start: SIGTERM while waiting
  exits cleanly, and SIGTERM while the application builds starts the drain as
  soon as it serves. The `plugin`, `config` and `user` commands refuse to run
  on a kernel schema that is behind and say "run `trovato migrate` first";
  once it is current, `plugin install`, `plugin migrate` and `config import`
  apply the plugin migrations they need, under the lock.
- **Unknown applied migrations** (in the database, not in this binary) are
  accepted unless their name marks them incompatible (see 3). This is what lets
  the previous image run on the new schema.
- **The check is run once, at boot.** Readiness does not re-read the schema on
  every probe. Under the rule in section 3, a running pod's code cannot become
  incompatible with forward migrations, so re-reading would only add load. A
  migration that does break the previous release is the documented exception:
  it needs a planned stop of the old pods (`UPGRADING.md`).

### 3. The compatibility rule: expand, then contract

**Every migration must leave the previous release working.** The previous
release's pods are still serving while the migration Job runs, and they are
what a rollback redeploys.

Allowed at any time ("expand"):
- new tables, new views, new functions;
- new nullable columns, or columns with a `DEFAULT`;
- non-unique indexes on existing tables built `CONCURRENTLY`, each as the only
  statement of a file whose first line is `-- no-transaction` (sqlx's
  directive, which the plugin runner follows too). `CONCURRENTLY` cannot run in a transaction block, and Postgres
  runs a string of several statements, which is how sqlx sends such a file, as
  one. `IF NOT EXISTS` is refused: a failed or cancelled build leaves an
  INVALID index under its name, and the retry must fail on it loudly (fix:
  `DROP INDEX CONCURRENTLY <name>` by hand, then rerun) rather than record the
  migration over it. Such a file runs with
  `lock_timeout` cleared, because the build waits for older transactions by
  design; the timeout is put back for every other migration. A `UNIQUE`
  index on an existing table is a new constraint and needs a marker. A
  `DROP INDEX CONCURRENTLY` likewise needs a `-- no-transaction` file of its
  own, and a marker, as every index drop does. A marker waives the
  compatibility refusals only, never these placement rules. Plain
  `CREATE INDEX` is fine on a table the same file creates;
- inserts and updates of rows the previous release reads the same way.

Only in a later release, once no released code reads or writes the object
("contract"):
- `DROP TABLE`, `DROP COLUMN`, `DROP VIEW`, `DROP FUNCTION`, `DROP TYPE`,
  `DROP SCHEMA`, `DROP INDEX` and `DROP CONSTRAINT` (the previous release's
  `ON CONFLICT` writes need its unique indexes and constraints);
- `RENAME` of a table or column;
- `ALTER COLUMN ... TYPE`, `SET NOT NULL`, `ADD COLUMN ... NOT NULL` without a
  `DEFAULT`, `ADD CONSTRAINT`, `ALTER COLUMN ... DROP DEFAULT`, `TRUNCATE`;
- `CREATE INDEX` without `CONCURRENTLY` on a table the file does not create
  (it blocks writes for the whole build).

**A rename, done properly:** release N adds the new column and writes both;
release N+1 reads the new one; release N+2 drops the old one with a marker
naming N+1.

**Enforcement, mechanical and cheap.** `crates/kernel/src/migration_rule.rs`
is a pure function over a migration's SQL, with no parser crate. Comments and
string literals are stripped first, then the statements are matched against
the list above. A unit test runs it over every kernel migration newer than the
cutoff (`20261127160002`, the newest on `main` when the rule was written; older
files are history, and their count is pinned so a file cannot be slipped in
under the cutoff) and every plugin migration. The unit test runs in
`./scripts/pre-commit-check.sh` (as a named step) and in CI (the shard 1 unit
test step, also named). A refused statement passes only if the comment lines
at the top of the file (before the first statement) carry

```sql
-- trovato:contract <release>: <what stopped using it>
-- e.g.  -- trovato:contract 0.108.0: item.legacy_flag unread since 0.108.0
```

`<release>` must be older than the workspace version: the release that stopped
using the object comes before the one dropping it. The checker cannot see
tags, so that is all it can hold a marker to. The marker covers
the file, which makes the reviewer's question concrete: did `<release>` really
stop using it? The checker cannot answer that. A reviewer can, by looking at
that release.

**Two years from now** the rule still holds because it lives in a unit test
that fails on the pull request that breaks it, not in a document. The list of
statements is small and grows only by adding a pattern and a test.

**Incompatible migrations, the escape hatch.** If a change cannot keep the
previous release working, the file is named `<version>_incompatible_<desc>.sql`
(kernel) or `<NNN>_incompatible_<desc>.sql` (plugin). The name is what an older
binary can see: sqlx records the description (`incompatible ...`) in
`_sqlx_migrations`, and plugin file names are stored in `plugin_migration`. An
older binary refuses to start on such a schema (with `MIGRATE_ON_START=false`,
to become ready), so a rollback across it
fails loudly instead of corrupting data. Below 1.0.0 such a release needs downtime, and
`UPGRADING.md` must say so. From 1.0.0 on the rule refuses the name outright:
there is no downtime path, and a change that would break the previous release
is staged across releases.

**Backfills (data migrations).** A migration that rewrites rows runs inside the
Job's transaction while the site serves. The budget: **at most about one
second of row locks on any table the site writes**, measured against the
largest install's row count. Anything bigger is not a migration. It is an
expand migration (new nullable column) plus a batched backfill that runs from
cron or the queue in batches of at most 1000 rows, one short transaction each,
plus a later contract migration once the backfill is done. `lock_timeout`
(section 1) is the safety net, not the plan.

### 4. Proof of rollback in CI

A CI job, `rollback`, takes two debug binaries: this branch's, which Build tests
built, and the **previous** one, from the Actions cache or built on a miss
([testing-ci.md](../testing-ci.md#the-rollback-jobs-programs)). It runs the branch's `trovato migrate` on a fresh database,
installs the site with the branch binary, then starts the previous binary on
that schema and passes a smoke test: ready, an anonymous page answers 200, and
a login succeeds. The driver is a test in `zero_downtime_test.rs`
(`previous_release_serves_on_this_schema`), skipped unless
`TROVATO_PREVIOUS_BIN` names the previous binary.

**Which "previous".** The newest `v*` release tag that already contains this
change (`crates/kernel/src/migrate.rs` exists in it). **No such tag exists
yet:** `v0.104.0` and older all migrate at boot with sqlx's default
`ignore_missing = false`, so no released binary can start on a schema with one
more migration. So, until the first release containing this change is tagged,
the job builds the **first parent of the commit under test** (for a pull
request's merge commit, the tip of `main` it merges into; on a push to `main`,
the previous commit), and says which it chose in its log. For this pull
request that is `main`. The branch adds no
kernel migration, so this run proves the harness works and that the branch
does not break an old binary's boot. Once a release with this change is
tagged, the same job proves the real rollback for every later pull request.
**Across an incompatible migration.** A tree holding a kernel migration
named `_incompatible_` that the previous release does not have cannot keep
that release serving; the name says so. For such a tree the job proves the
other half of the contract instead: the previous binary, started on the new
schema, refuses to start with the "marked incompatible" error, and the job
accepts `previous binary: refused the newer incompatible schema` as its
evidence line in place of the login. Every other tree keeps the serve and
login check. This holds for every pull request after such a migration
merges, too, until a release containing it is tagged and becomes the
"previous" one. Decided 2026-12-01 (BG4c, the `site_config` key change):
Trovato is not launched yet, so a faster change with planned downtime wins
over staging it as expand then contract across two releases.

The in-tree test `binary_without_newest_migration_serves_on_newer_schema` proves
the tolerant path itself today. It starts the branch binary on a schema that
holds a migration the binary does not know.

Both builds share one target directory and the dependency cache, so the job
compiles the workspace crates twice and the dependencies once.

### 5. Probes

| Path | Answers | Anonymous body |
|---|---|---|
| `/health/live` | always 200 while the process runs; no dependency is checked | `{"status":"alive"}` |
| `/health/ready` | 200 when Postgres and Redis answer, the schema was compatible at boot, plugins are loaded (true once the full app is serving), and the server is not draining; otherwise 503 | `{"status":"ready"}` / `{"status":"not ready"}` |
| `/health` | as today: 200 when Postgres and Redis answer, else 503 | `{"status":"healthy"}` / `{"status":"unhealthy"}` |

- **Liveness never looks at a dependency**, so a database blip takes pods out
  of rotation (readiness) and never restarts them (liveness).
- **Cheap and bounded.** Postgres and Redis are checked at most once per second
  per process, whatever the probe rate. The result is cached behind a
  single-flight lock: concurrent probes wait for the one check in progress and
  share it. Each check has a 2 second timeout, so a hung dependency cannot pile
  up waiters. `/health/live` touches nothing.
- **No session, cookie or visitor rate-limit bucket.** The probes stay in the
  router where `/health` is today, so the security headers still apply. They are
  exempted by path (`routes::health::is_probe_path`) from maintenance mode,
  the installer redirect, redirects, path aliases and language negotiation,
  the same way `/health` was already exempted from the last four; and, for
  `GET` and `HEAD` only (`is_probe`), from both rate limiters (no bucket is
  touched), the bearer and API token lookups (`HEALTH_TOKEN` is not a user's
  credential) and the session index. Any other method on a probe path answers
  405 and is charged like any visitor request. No handler reads the session, so
  no cookie is ever set, and a probe never costs a Redis round trip beyond the
  cached `PING`. The trusted `/health` details (an uncached report) are bounded
  at 4 seconds.
- **Details only for a trusted caller.** Pool statistics, the services report
  and the per-dependency booleans go only to a caller that is either
  - connected from a loopback address with **no** `X-Forwarded-For`,
    `Forwarded` or `X-Real-IP` header. The no-header condition matters because a
    reverse proxy on the same host connects from loopback, and its visitors must
    not count as local. A proxy on the same host or in the same pod that
    connects from loopback *without* adding one of those headers would defeat
    this, so such a deployment must not route `/health` through it. Service
    mesh sidecars do exactly that (Istio's inbound proxy connects from
    127.0.0.6, Linkerd's from loopback, neither adding `X-Forwarded-For` by
    default): in a meshed pod every caller looks local, so either keep
    `/health` out of the mesh or accept that anything that reaches the pod
    sees the details (as everyone did before this change); or
  - presents `Authorization: Bearer <HEALTH_TOKEN>`, compared in constant time
    (as SHA-256 digests, so the length does not show), when `HEALTH_TOKEN` is
    set. The probes have no rate limit, so a token shorter than 32 characters
    refuses to start (`openssl rand -hex 32` makes one).

  Everyone else gets the status word only. Existing tests that read
  `postgres`/`redis` from `/health` run as a loopback caller, so they still see
  them.

### 6. Shutdown and draining

On **SIGTERM**:
1. Readiness turns false at once (`/health/ready` answers 503).
2. The resident queue runner stops taking new batches. A batch already claimed
   finishes (waited for only when a drain is configured; a single server exits
   as before), or, if the process is killed first, its claim lease
   (`locked_until`) expires and another process takes it. That is the "release"
   half.
3. The server keeps accepting and serving for `SHUTDOWN_DRAIN_SECS`.
4. It stops accepting, finishes in-flight requests, stops the remaining
   background tasks (search analytics flush once more, as today, and the queue
   runner's batch) and closes the pool, all within one `SHUTDOWN_TIMEOUT_SECS`
   (existing setting, default 30) counted from when it stops accepting, and
   exits. (The in-flight wait is bounded only when a drain is configured; see
   below.) With a drain, the worst case is `SHUTDOWN_TIMEOUT_SECS` + 1.5
   seconds: half a second for background tasks, then at least a second to
   close the pool, even when the in-flight wait used the whole budget. Without
   one, closing the pool gets its own `SHUTDOWN_TIMEOUT_SECS`, as before.
   With trace export on (BG14), the spans still in the export batch are then
   sent for at most 3 more seconds, so the worst case is
   `SHUTDOWN_TIMEOUT_SECS` + 4.5 seconds.

`SHUTDOWN_DRAIN_SECS` defaults to **5 when running under Kubernetes**
(`KUBERNETES_SERVICE_HOST` is set, which the kubelet does in every pod), and
**0 otherwise**. With 0 a single server stops as it does now: it waits for
in-flight requests (a long streaming response included) without limit, and
`SHUTDOWN_TIMEOUT_SECS` bounds the background work and closing the pool. With
a drain configured, in-flight requests are cut off at `SHUTDOWN_TIMEOUT_SECS`
too, so the pod exits inside its grace period. **SIGINT** (Ctrl-C at a
terminal) never drains. Five seconds covers endpoint removal reaching kube-proxy and the
ingress controller in a normal cluster. The `preStop` pause in the manifest
covers the same window before the process even hears about it. The two
together make it hold for load balancers that watch readiness and for those
that watch endpoints.

`terminationGracePeriodSeconds` must exceed `preStop` + drain +
`SHUTDOWN_TIMEOUT_SECS`. The example uses 5 + 5 + 30 + 5 = 45; its 5 of
margin covers the 1.5 seconds past the budget, and the 3 second export flush
when trace export is on.

The external cron trigger (`POST /cron/{key}`) is an HTTP request. It is an
in-flight request like any other, and cron's Redis lock already keeps it to
one process.

### 7. Docker and Kubernetes

- `Dockerfile` `HEALTHCHECK` uses `/health/live`. A container waiting for
  migrations is alive, not unhealthy.
- `deploy/kubernetes/`, plain YAML, no Helm: `migrate-job.yaml` (runs
  `trovato migrate`), `deployment.yaml` (`MIGRATE_ON_START=false`, liveness on
  `/health/live`, readiness on `/health/ready`, `preStop` sleep,
  `terminationGracePeriodSeconds: 45`, `RollingUpdate` with `maxUnavailable: 0`
  and `maxSurge: 1`) and `service.yaml`. A CI job validates them with
  `kubeconform`, a single static binary downloaded and checksum-verified in
  one step.

### Settings added

| Setting | Default | Meaning |
|---|---|---|
| `MIGRATE_ON_START` | `true` | migrate at start (`serve` and subcommands) |
| `SHUTDOWN_DRAIN_SECS` | 5 under Kubernetes, else 0 | serve this long after SIGTERM while not ready |
| `HEALTH_TOKEN` | unset | bearer token (32 characters or more) that sees health details from anywhere |

## Shared state across releases (B553)

Expand then contract covers the schema. During a rolling upgrade two releases
also share everything else they put in Redis and Postgres: sessions, cache
entries, queued jobs. Each shared format belongs to one of three classes, and
each class has one rule.

1. **Cache entries.** Every value the kernel writes to the shared cache
   (`cache::CacheLayer`) or the page cache starts with its format,
   `v1:` (`cache::VALUE_FORMAT`). A value without one was written before
   formats were numbered and is format 1. A reader meets another format as a
   miss, logged at DEBUG, and its write never replaces an entry in a later
   format (one Lua script reads the prefix and sets: one round trip, as the
   `SETEX` it replaces was, once the script is loaded; the first call on a
   Redis that does not hold it yet loads it, one round trip more). So a newer server's entries stand while an
   older server runs beside it, and the older one computes what it needs.
   Keys never carry the release. Raise `VALUE_FORMAT` when any cached
   encoding changes in a way the previous release would misread. Two kinds
   of value carry no prefix (`CacheLayer::set_plain`): a plugin's own, whose
   format is the plugin's, and the group grant epochs, which are signals, so
   a write never refuses them and neither release drops the other's
   invalidation.
2. **Sessions and other short lived state** (CSRF tokens, WebAuthn
   challenges, recovery flows, OAuth codes, the device registry). Both
   releases must read what either writes, so these change by addition only:
   a new field is optional with a default, an unknown field is ignored (no
   `deny_unknown_fields`), nothing is renamed and no type changes. A
   revocation or a logout is a deletion (the session record, the device's
   registry entry), the same in every release, so each honours the other's.
3. **Jobs.** A kernel job payload and a mail secret reference carry `"v"`
   (missing means 1). A worker that meets a later `v` gives the job back
   without counting an attempt, while the claim is still the one it took, and
   looks again in a minute, so a server of the later release runs it; mail it
   gives back spends none of the site's limit; a later release reads every earlier `v`. A
   kernel timer this server has no handler for is left the same way. A queue
   with no worker on this server is not claimed at all.

**Golden samples.** One encoded sample of each format below is committed under
`crates/kernel/tests/fixtures/state-formats/`, and the unit test
`state_formats` decodes each with the code that reads it in production (the
session record, which only the store can decode, is read in
`state_formats_test`). Every file there must have a reader in that test and
every reader a file. A change that can no longer read a committed sample
fails; a format changes only by adding a sample for its new version beside
the old one, which stays readable for one release.

### Inventory

Redis keys are shown without the `t:{site}:` and `st:{stage}:` prefixes that
`CacheLayer::tenant_stage_key` adds. "Additive" means rule 2. Plugin owned data
(plugin tables, a plugin's own cache values and job payloads) is out of scope.

| Format | Where written | Where read | Encoding | How it evolves | Sample |
|---|---|---|---|---|---|
| Shared cache values: `search_settings`, `sitemap:items:…`, `search_expand:…`, `group:grants:…` | `cache::CacheLayer::set` | `CacheLayer::get`, `get_many` | `v1:` then JSON (`SearchSettings`, `BoundaryList`, `Vec<String>`, `TypeGrants`) | rule 1 | `cache-value.txt`, `cache-value-unnumbered.txt`, `search-settings.json`, `sitemap-boundaries.json`, `group-grants.json` |
| Group grant epochs `group:grants:epoch:…` | `group::rules` `forget_user`, `forget_type` (`CacheLayer::set_plain`) | `group::rules` `epochs` (`get_many_plain`) | a random UUID, no prefix | a signal, not an encoding: written whatever the key holds, so neither release drops the other's invalidation | none |
| Plugin cache values `plugin:{plugin}:{bin}:{key}` | `host::cache` `set` (`CacheLayer::set_plain`) | `host::cache` `get` (`get_plain`) | the plugin's string, no prefix | plugin owned: the kernel adds nothing, so neither release hands a plugin the other's envelope | none |
| Cache tags `tag:{tag}` | `CacheLayer::set` | `CacheLayer::invalidate_tag` | set of key names | names only | none |
| Page cache entries `page:v1:e:{hash}` | `cache::page::PageCache::store` | `PageCache::lookup` | `v1:` then JSON `page::Entry` | rule 1 (`page:v1:` names the key layout; an `Entry` change raises `VALUE_FORMAT`) | `page-entry.txt`, `page-entry-unnumbered.txt` |
| Page cache versions `page:v1:tags`, `page:v1:purges` | `cache::page::invalidate` | `PageCache::lookup`, `store` | integers; `~epoch` a UUID | a field nobody reads is ignored | none |
| Cache generations `cache:gen` | `cache::generation` (`queue_bumps`, `bump_now`) | `generation` `poll` | integer per `CacheKind` name, `_epoch`, `_scoped_seq` | a field this release does not know is ignored | none |
| Site scoped generations, stream `cache:gen:scoped` | `generation` `queue_bumps` | `generation` `poll`, `parse_entry` | entry fields `k` (kind) and `t` (site), no `v` | an unknown field is ignored, and an entry it cannot read clears every cache: for an invalidation, doing more than asked is the safe reading, so it needs no version |  `cache-generation-entry.json` |
| Geocode answers, `geocode_cache.answer` (Postgres) | `services::geo` `cache_put` | `services::geo` `cache_get` | JSON `GeocodeResponse`; the key hashes `geo.geocode/1` | the format is in the key, so two formats never meet | `geocode-answer.json` |
| Session record `{session id}` | `tower_sessions_redis_store::RedisStore` | the same store | MessagePack `Record { id, data, expiry_date }`, `data` a map of JSON values | the crate's format, pinned by `Cargo.lock`; the sample fails a bump that changes it | `session-record.msgpack` |
| Session values: `user_id`, `tenant_id`, `device_id` (UUIDs), `session_registered`, `remember_me`, `password_change_required`, `second_factor_required`, `second_factor_setup_required` (booleans), `active_stage`, `active_language`, `login_notice`, `recovery_flow`, `external_login_binding` (strings), `delete_reauth_at` | `routes::auth`, `middleware::session_tracking`, `routes::recovery`, `routes::external_login`, `routes::user_delete` | the same modules | one JSON value per key inside the record | additive: a new key, never a new type for a key | `session-record.msgpack` holds those of a signed in session; the structured values have their own rows |
| CSRF tokens, session key `csrf_tokens` | `form::csrf::generate_csrf_token` | `verify_csrf_token` | JSON list of `{hex}:{unix}` | additive; an entry in another shape is skipped and kept | `csrf-tokens.json` |
| Status messages, session key `messages` | `routes::flash::set` | `routes::flash` `stored` | JSON `Vec<flash::Message>` | additive | `flash-messages.json` |
| Chat history, session key `chat_history` | `routes::api_chat` | `routes::api_chat` | JSON `Vec<ai_chat::ChatTurn>` | additive | `chat-history.json` |
| WebAuthn challenges, session keys `webauthn_reg`, `webauthn_auth`, `delete_webauthn_auth` | `routes::webauthn`, `routes::user_delete` | the same | JSON `PendingRegistration`, `PendingAuthentication` around webauthn-rs state | additive; the inner state is webauthn-rs's, pinned by `Cargo.lock` | `webauthn-registration.json`, `webauthn-authentication.json` |
| Recovery grant, session key `recovery_grant` | `routes::recovery` | `routes::recovery` | JSON `RecoveryGrant` | additive | `recovery-grant.json` |
| External login wait, session key `external_login_pending` | `routes::external_login` | `routes::external_login` | JSON `Pending` with `external_identity::Identity` | additive | `external-login-pending.json` |
| Sign in waiting for a code, session key `pending_sign_in` | `routes::sign_in` | `routes::sign_in` | JSON `sign_in::Waiting` with its `Asked` flattened in | additive | `sign-in-pending.json` |
| Admin screens' one request notes (`admin_confirm_pending`, `theme_preview.{site}`, `webhook_new_secret`, `admin_people_notice` and like keys) | the admin routes | the same | JSON | additive; a value that does not read is no value, and the screen starts again | `admin-confirm-pending.json` |
| Device registry `user_sessions:{user}` | `services::session_registry::SessionRegistry::put` | `SessionRegistry::get`, `list` | hash, device id to JSON `SessionEntry` | additive. A missing entry is a revocation in every release | `session-registry-entry.json` |
| OAuth codes `oauth:code:{id}`, replay marks `oauth:used:{id}` | `services::oauth` `issue_code`, `TAKE_CODE` | `services::oauth` `exchange_code` | JSON `CodeData`; a family UUID or `used twice` | additive | `oauth-code.json` |
| Recovery flows `recovery_flow:{id}` | `services::recovery_flow::RecoveryFlowStore::put` | `RecoveryFlowStore::get` | JSON `RecoveryFlow` | additive | `recovery-flow.json` |
| External login ceremonies `oidc:{state}` | `routes::external_login` `begin` | `routes::external_login` `finish` | JSON `Ceremony` | additive | `oidc-ceremony.json` |
| Batch operations `batch:{id}` | `batch::BatchService::save` | `BatchService::get` | JSON `BatchOperation` | additive | `batch-operation.json` |
| Last cron run `cron:last_run`, resume list `cron:tap_cron_resume` | `cron` `record_run`, `save_tap_cron_resume` | `cron` `last_run`, `tap_cron_resume` | JSON `LastCronRun`; JSON list of UUIDs | additive | `cron-last-run.json`, `cron-tap-cron-resume.json` |
| MCP sessions `mcp:session:{id}` | `mcp::session_store` `store` | `mcp::session_store` `load` | JSON of rmcp's `SessionState` | rmcp's format, pinned by `Cargo.lock` | `mcp-session.json` |
| Form state, `form_state_cache.state` (Postgres) | `form::FormService::save_state` | `FormService::load_state` | JSON `FormState` | additive. An edit form of a comment adds `comment` and `comment_links` to `extra`; a state without them saves the text and changes no field | `form-state.json`, `form-state-comment.json` |
| Passkeys, `webauthn_credentials.passkey_json` (Postgres) | `models::webauthn_credential` | the same | JSON webauthn-rs `Passkey` | webauthn-rs's format, pinned by `Cargo.lock` | `webauthn-passkey.json` |
| Import reports, `import_job.report` (Postgres) | `import::job` `report_to_json` | `import::job` `report_from_json` | JSON `StoredReport` | additive | `import-report.json` |
| Stage publish records, `stage_publish` `counts`, `items`, `groups`, `undo` (Postgres) | `stage::StageService` publish | `stage::service` `record_of` | JSON `PublishRecordCounts`, `Vec<PublishedItem>`, `Vec<ReviewGroup>`, `Vec<UndoEntry>` | additive; an undo entry of a kind this release lacks is refused, not guessed | `stage-publish-record.json` |
| Export parts, `data_export_job.parts` and `gather_export_job.parts` (Postgres) | `services::data_export`, `batch::gather_export` `step` | `data_export` `remove_parts`, `gather_export` `uris_of` | JSON lists of `{uri, size}` and `{uri, rows, skipped, bytes}` | additive | `data-export-parts.json`, `gather-export-parts.json` |
| Kernel jobs, `plugin_queue.payload` of `__kernel_batch`, `__kernel_gather_export`, `__kernel_comment_delete`, `__kernel_unique_check` and `__kernel_search_vectors` | `batch::BatchExecutor::submit`, `batch::gather_export`, `content::comment_kind`, `content::unique_check`, `services::catalogue_split` | `cron` `run_batch_job`, `run_gather_export_job`, `run_comment_delete_job`, `run_unique_check_job`, `drain_search_vectors` | JSON `{"v": 1, "batch_id"}`, `{"v": 1, "export_id", "part"}`, `{"v": 1, "host", "key"}` (`comment_kind::DeleteJob`), `{"v": 1, "check"}`, `{"v": 1, "type"}` | rule 3 | `kernel-batch-job.json`, `kernel-batch-job-unnumbered.json`, `gather-export-job.json`, `gather-export-job-unnumbered.json`, `comment-delete-job.json`, `comment-delete-job-unnumbered.json`, `search-vectors-job.json`, `search-vectors-job-unnumbered.json`, `unique-check-job.json` |
| Jobs of a queue with no worker here (a later release's `__kernel_*`, a plugin not enabled here) | any producer | `cron` `drain_plugin_queues` | the row | never claimed, so never failed | none |
| Mail secret references, `mail_outbox.secret` | `services::email::EmailService` `queue` | `services::mail_worker::MailWorker` `outgoing` | JSON `{"v": 1, "kind", …}` (`MailSecret`) | rule 3 | `mail-secret.json`, `mail-secret-unnumbered.json` |
| Mail attachments, `mail_outbox.attachments` | `services::email` | `mail_worker` `decode_attachments` | JSON list of `{filename, content_type, bytes_base64}` | additive, read field by field | `mail-attachments.json` |
| Inbound events, `inbound_event` rows and the `{"event": id}` job each routed plugin's worker gets | `inbound::intake` | the plugins' `tap_queue_worker`, through the plugin contract | JSON `headers`, `detail`, `routed_by`; the job a JSON object | additive, frozen with the plugin contract | none: read by plugins |
| Text messages `message_outbox`, search index changes `search_index_queue` | `services::message`, `search::index_queue` | their workers | columns only | the schema rule (section 3) | none |
| Kernel timers, `scheduled_timer` rows owned by `kernel` | `timer::set` | `timer::TimerService` `fire` | columns; the payload goes to the handler | rule 3: no handler here means a later release's timer, left for it | none |
| Lockout, rate limit and limit event counters: `lockout:*`, `rate:*`, `limit_events:{hour}` | `lockout`, `middleware::rate_limit`, `services::limit_events` | the same | integers, `locked`, sets of addresses | counters have no encoding to drift; a field it does not know is skipped | none |
| Markers: `cron:lock`, `cron:search_analytics_prune`, `mail_webhook:token:{token}`, `sign_in:used:{nonce}`, `sign_in:released:{digest}` | `cron`, `routes::mail_webhook`, `routes::sign_in` | the same | strings compared exactly or by presence | none to drift | none |
| Postgres `NOTIFY` channels `trovato_timer`, `trovato_import_job` | `timer`, `import::job` | their `listen` loops | a time in milliseconds, a job id: both only wake a loop, which then reads the table | a payload it cannot parse still wakes it | none |

There is no Redis pub/sub channel: `redis_conn` refuses one, and servers tell
each other through the generation hash and stream above. What a server hands
its own plugins as a tap's input (`tap_cache_purge`'s `{tags, all}` and the
rest) never crosses to the other release; the plugin contract freezes it.

**Follow ups.** Configuration stored as JSON (`gather_query.definition`,
`vote_kind.config`, `site_config` values) is shared too, and parts of it refuse
unknown fields. It changes when an administrator saves, not on every request,
and is left to the configuration schema work.

## What this does not build, and why

- **Down migrations or schema rollback.** Out of scope (BL-80 stays open for
  it). A rollback is the previous image on the current schema.
- **A schema version table or compatibility floor.** The incompatible-name
  marker gives an older binary the one bit it needs, using tables that already
  exist.
- **Re-checking the schema on every readiness probe.** See section 2. It would
  cost one query per probe and buy nothing under the rule.
- **A Helm chart, an operator, autoscaling, a service mesh.** Out of scope; the
  manifests are examples.
- **A SQL parser crate for the rule.** The statements refused are few and
  keyword-shaped. A parser would be a dependency for a check that only has to
  be right about a dozen patterns. **No new crate** is added anywhere.
- **Startup probe.** Readiness already covers a slow boot. Liveness never
  fails during boot because the waiting server answers it.
- **Draining the queue to empty.** Shutdown finishes the current batch, not the
  queue. Leases cover the rest.

## Plugin API and security

No change to the plugin SDK, the WIT interface or any host function. The plugin
API is untouched. Security checks are strengthened, not weakened: `/health`
stops publishing pool statistics and the services report to the internet, and
the probes no longer touch the visitor rate-limit buckets. Leaving the buckets
removes no protection, because each probe costs at most one cached check per
second.

## Tests

In `crates/kernel/tests/zero_downtime_test.rs`, a new target named to sort
after every existing kernel target, so the CI shard assignment of existing
files does not move (`scripts/ci-test-shard.sh` partitions by sorted index):

- two `trovato migrate` processes started together both succeed and every
  migration is applied once;
- with `MIGRATE_ON_START=false` and an unmigrated database, `serve` answers
  live 200 and ready 503, leaves the schema untouched, then becomes ready on
  its own after `trovato migrate`;
- a binary without the newest migration starts and serves on a schema that has
  it; one marked incompatible keeps it not ready;
- `/health/live` stays 200 with Postgres gone; `/health/ready` goes 503;
- after SIGTERM, `/health/ready` is 503 within the drain while a slow
  in-flight request still completes;
- an anonymous `GET /health` reveals no pool statistics;
- the rollback smoke test (CI `rollback` job only).

Unit tests in `migration_rule.rs`: a sample `DROP COLUMN` fails without the
marker and passes with it, plus each refused pattern and each allowed one.
