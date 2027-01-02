# Upgrading and rolling back

How to move a running site to a new release, and back. The rule every
migration follows (expand, then contract) is in
[UPGRADING.md](../../UPGRADING.md#upgrading-with-no-downtime-and-rolling-back);
the design is [docs/design/upgrades-and-probes.md](../design/upgrades-and-probes.md).

Read the new release's `UPGRADING.md` entry first. Before 1.0.0, if it names a
migration as **incompatible**, that release needs planned downtime and cannot
be rolled back by image: stop every server, run `trovato migrate`, then start
the new release. From 1.0.0 on there is no such release and no downtime path;
see [no downtime from 1.0.0](#from-100-every-change-is-staged).

A build of `main` has changes that are not released yet. Their notes are in
[upgrading.d/](../../upgrading.d/), one file each. Read those as well, oldest
first by the time in the name, wherever this page says to read the release's
`UPGRADING.md` entry.

The published image runs as user 10001 since 0.108.0. Coming from an older image,
[hand over its volumes](container-user.md#handing-over-a-volume) with the servers
stopped, or follow the order [for servers that keep running](container-user.md#with-servers-running).

## On one server: nothing changes

With the default settings (`MIGRATE_ON_START` unset, or `true`):

1. Stop the server.
2. Install the new binary (or `docker pull` the new image).
3. Start it. It applies pending migrations, kernel then plugins, and serves.

To see what it will do before you start it:

```sh
trovato migrate --dry-run
```

If the site is more than one release behind, the new binary refuses to start.
With the server stopped, take a backup, run `trovato migrate --servers-stopped`,
and start it ([Skipping releases](../../UPGRADING.md#skipping-releases)).

**Rolling back:** install the previous binary and start it. It accepts the
migrations the newer release applied and serves. Do not touch the database.

`systemd`, `docker stop` and Ctrl-C stop the server as fast as they always
have: there is no drain unless `SHUTDOWN_DRAIN_SECS` says so.

## On Kubernetes

The example manifests are in [deploy/kubernetes/](../../deploy/kubernetes/):
a migration Job, the Deployment (`MIGRATE_ON_START=false`, liveness on
`/health/live`, readiness on `/health/ready`, a `preStop` pause,
`terminationGracePeriodSeconds: 45`, `maxUnavailable: 0`) and a Service.

### Upgrade

1. Read the release's `UPGRADING.md` entry.
2. Optionally, see what will be applied. This has to run the **new** image,
   because a running pod's binary does not know the new migrations:

   ```sh
   sed -e 's/0.107.0/0.107.1/g' -e 's/name: trovato-migrate-/name: trovato-dry-run-/' \
       -e 's/"migrate"\]/"migrate", "--dry-run"]/' \
       deploy/kubernetes/migrate-job.yaml | kubectl apply -f -
   kubectl wait --for=condition=complete --timeout=5m job/trovato-dry-run-0.107.1
   kubectl logs job/trovato-dry-run-0.107.1
   ```

3. Run the migration Job for the new release, and wait for it. The old pods
   keep serving throughout, because every migration keeps them working.

   ```sh
   sed 's/0.107.0/0.107.1/g' deploy/kubernetes/migrate-job.yaml | kubectl apply -f -
   kubectl wait --for=condition=complete --timeout=15m job/trovato-migrate-0.107.1
   ```

   Run it for every release, also one without migrations: it records the release,
   and the new servers wait for that.

   A release that would skip others is refused, changing nothing. Go through the
   releases the log names, or stop the site and take them in one step:
   `kubectl scale deployment/trovato --replicas=0`, wait until no server is left,
   take a backup, and run the Job with `"migrate", "--servers-stopped"` as its command.
   Scale up again after step 4.

   If it fails, read `kubectl logs job/trovato-migrate-0.107.1`. A failed
   migration rolls back its own transaction and the old pods are unaffected.
   The exception is a concurrent index build (a `-- no-transaction`
   migration, the kernel's or a plugin's): if it fails it leaves an INVALID index, and every retry fails
   with "already exists" until you run `DROP INDEX CONCURRENTLY <name>;`
   (the name is in the error); then rerun the Job.
   A statement that cannot get its table lock within one second is cancelled
   and tried again, up to 20 tries in all, so no query on that table queues
   more than about a second behind its wait. If a long query still holds the
   table after the last try, the Job fails, naming the table and
   the transaction holding it when it could look them up during the wait; the Job then runs again by itself (`backoffLimit: 3`).

4. Roll out the new image:

   ```sh
   kubectl set image deployment/trovato trovato=ghcr.io/jeremyandrews/trovato:0.107.1
   kubectl rollout status deployment/trovato
   ```

   Each new pod becomes ready only once Postgres and Redis answer and its
   plugins are loaded. Only then does an old pod receive SIGTERM. It reports not
   ready at once, keeps serving through the `preStop` pause and
   `SHUTDOWN_DRAIN_SECS`, finishes its in-flight requests, and exits.

A server leaves only when another one is ready to serve, and it finishes what
it holds, which is the way a zone is emptied for a failure. On AWS a new pod
also waits for the load balancer to call it healthy before an old one goes,
and `deploy.sh` and `rollback.sh` first note on each running server which zone
it stands in (`controller.kubernetes.io/pod-deletion-cost`), so that the old
release leaves one zone before it leaves the next, also where a zone has two.
Kubernetes follows that order as well as it can; it does not promise it. So every deploy practises the failover path, and the monthly
[drills](../../deploy/aws/README.md#14-the-drills) measure it under load.

A pod that starts before step 3 has finished does not crash loop. It answers
`/health/live` 200 and `/health/ready` 503, notices within two seconds of the
Job finishing, and becomes ready once it has loaded its plugins.

### Roll back

Redeploy the previous image. Never roll back the schema.

```sh
kubectl rollout undo deployment/trovato
kubectl rollout status deployment/trovato
```

An image older than a security release (`Rollback floor: yes` in its
[UPGRADING.md](../../UPGRADING.md#rolling-back) entry) does not become ready on
that release's schema: go forward to a fixed release instead.

The previous image runs on the newer schema. When the fix ships, upgrade again
from step 1. If it is a later release than the one you rolled back, stop the
servers for it, as for skipped releases: they are two releases behind it.

### Probes

| Path | 200 when | Use for |
|---|---|---|
| `/health/live` | the process answers (nothing else is checked) | `livenessProbe`, Docker `HEALTHCHECK` |
| `/health/ready` | Postgres and Redis answer, the schema is ready, plugins are loaded, not draining | `readinessProbe`, load balancer health checks |
| `/health` | Postgres and Redis answer (unchanged) | existing monitors |

Each answers `{"status": "..."}` to an anonymous caller, at most one dependency
check a second however often it is asked, with no session and no rate limit.
The details (per-dependency booleans, pool statistics, the services and circuit
breaker report) go to a caller on loopback with no forwarding header, or to one
sending `Authorization: Bearer $HEALTH_TOKEN`. A proxy in the same pod that
connects from loopback without adding `X-Forwarded-For` would make every
visitor look local, so do not route `/health` through one. A service mesh
sidecar (Istio, Linkerd) does exactly that: in a meshed pod, keep `/health`
out of the mesh or accept that every caller sees the details. The probes
have no rate limit, so a `HEALTH_TOKEN` shorter than 32 characters refuses to
start; `openssl rand -hex 32` makes one.

```sh
kubectl exec deploy/trovato -- curl -s localhost:3000/health
curl -s -H "Authorization: Bearer $HEALTH_TOKEN" https://example.com/health
```

### Settings

| Setting | Default | Meaning |
|---|---|---|
| `MIGRATE_ON_START` | `true` | `serve` applies pending kernel and plugin migrations when it starts; the other subcommands apply the kernel's |
| `SHUTDOWN_DRAIN_SECS` | 5 under Kubernetes, 0 elsewhere | after SIGTERM, keep serving this long while reporting not ready |
| `SHUTDOWN_TIMEOUT_SECS` | 30 | with a drain: one budget for in-flight requests, the queue runner and closing the pool; without one, as before, in-flight requests are not bounded and only closing the pool is |
| `HEALTH_TOKEN` | unset | bearer token (32 characters or more) that sees the health details from anywhere |

Keep `terminationGracePeriodSeconds` above `preStop` + `SHUTDOWN_DRAIN_SECS` +
`SHUTDOWN_TIMEOUT_SECS` (one budget for in-flight requests, background work and
closing the pool) plus a few seconds.

## From 1.0.0: every change is staged

A migration from 1.0.0 on never needs the servers stopped, and the migration
rule (`crates/kernel/src/migration_rule.rs`) refuses a kernel or plugin
migration file named `_incompatible_`, with or without a contract marker.
There is no downtime path. A change that would break the previous release is
split across releases:

1. Release N adds the new column, table or index, and writes to both shapes.
2. Release N+1 switches reads to the new shape.
3. A release later drops the old one, once nothing reads it and a rollback to a
   release that still did is no longer wanted.

A column that holds sensitive data is scrubbed (set to `NULL` in a batched job)
in the release that stops reading it, not left until the release that drops it.

While a migration runs, a statement waits at most one second for a table lock
and is tried again, so a long query cannot hold up the other queries on its
table (see [Upgrade](#upgrade), step 3). Once a statement has its lock, the
table waits until the migration commits, so the work done under an exclusive
lock stays short and a backfill runs as a batched job.
