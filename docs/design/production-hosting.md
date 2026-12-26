# Production Hosting on AWS: One Region, One Command

Status: decided (BG16). Part 1 (`bg16-s3-storage`, the S3 file store) is built
with this document. Part 2 (`bg16-infra`: `deploy/aws/`, the sleep profile, TLS
to Postgres and Redis, the CI checks) is built; its additions are decisions 14
to 18 and the changes marked "(part 2)" below. Part 3 (`bg16-ops`) is built:
the drills, mail through Postmark and what a failover needs (decision 20),
then paging, the status page, break glass and the release copy; its changes
are marked "(part 3)".

**Not applied to any cloud account.** Everything in `deploy/aws/` is checked by
`tofu validate`, tflint, trivy and kubeconform in CI, and the SQL, the image
and the TLS are proved locally; nothing has been applied to AWS. The first
apply is Jeremy's, by `deploy/aws/README.md`, and the scratch environment
(decision 13) is where it should happen first.

## Goal

Everything needed to stand the Trovato hosting network up on AWS in one region with one
command once credentials exist: infrastructure as code for the cluster, managed
Postgres, Redis and S3; Trovato keeping files in S3 so any number of pods can
serve them; backups whose restore is proved by a drill; alerts that page only
for what a human must fix; and a public status page that stays up when the
platform is down. Nobody is woken at night for something that heals itself.

The Trovato hosting network, on `trovato.site`, is a hosted site network (BG4, `docs/design/hosted-tenancy.md`)
run from Italy by one operator, with Cloudflare in front (BG9 page cache, BG17
custom domains). Readers are served from Cloudflare's cache, so the app can
restart without readers noticing; writes and the admin need the app. Later work
adds more regions, one install per region, with sites moved between them by
export and import, so nothing here assumes one region forever. The fleet layer
for many installs and regions (registry, routing, moves, upgrades) is
[fleet.md](fleet.md).

The owner also holds `trovato.blog` and may add it later as a second base domain; nothing in 1.0 uses it.

## What `main` does today (rechecked at `fe9bdfde`)

- Files: `FileStorage` (`crates/kernel/src/file/storage.rs`) had one
  implementation, `LocalFileStorage`. The `/files/{*path}` route
  (`routes/file.rs`) checks access on every request (`ItemService::file_access`)
  and sends `public, max-age=604800` only when an anonymous visitor would be
  allowed the same file, else `private, no-store`. Image style derivatives were
  written by `ImageStyleService::save_derivative` to `UPLOADS_DIR/styles/...`
  with `std::fs`, outside the trait. Several servers needed a `ReadWriteMany`
  volume (`docs/deployment/multi-server.md`: "Object storage is not
  supported"). A file the store did not hold was recognised by matching the
  words "not found" in the error text, which `LocalFileStorage`'s
  `failed to read file` context never contained.
- BG10 is merged (#263): `trovato migrate` (one lock, `--status`, `--dry-run`),
  `/health/live` and `/health/ready`, drain on SIGTERM, the expand-then-contract
  migration rule, and example manifests in `deploy/kubernetes/` (a migrate Job,
  a Deployment with probes, a Service, a `ReadWriteMany` claim for uploads).
- BG14 is merged: `/metrics` (prometheus-client) answers only loopback or
  `Authorization: Bearer <METRICS_TOKEN>`, with `http_requests`,
  `http_request_duration_seconds`, `db_query_duration_seconds`,
  `cache_hits`/`cache_misses`/`cache_sets`, `trovato_db_pool_*`,
  `trovato_circuit_breaker_email` and others; OTLP trace export.
- There is no infrastructure code, no backup or restore procedure, no alert
  rule and no status page anywhere in the repository.
- Postgres needs: `pgvector` if present (the embeddings migration enables it
  when it can and skips it otherwise), `pg_advisory_lock` for migrations
  (session level), and ICU collations, all of which RDS for PostgreSQL 16 has.
- Redis holds: sessions, rate limit counters, the shared cache and its
  generations (`cache:gen`), cron locks and replay keys. The mail outbox and
  the plugin queue are in Postgres
  (`docs/design/mail-queue.md`, `docs/plugin-queue.md`).

**Rechecked at `25e12179` for part 2:**

- Trovato could not connect to RDS or ElastiCache at all: `sqlx` was built
  without a TLS feature ("TLS upgrade required by connect options but SQLx
  was built without TLS support enabled"), and neither `redis` nor `fred`
  had one, so a `rediss://` URL was refused. `rds.force_ssl` and
  ElastiCache's required in-transit encryption allow nothing else. Part 2
  turns TLS on (decision 18).
- A server on EKS with no Pod Identity association started and logged the
  bucket as unreachable (`StoreUnreachable`): the credential lookup failing
  looked like a network fault, so a missing association passed a rollout.
- An S3 error's text carried S3's response body, and a `SignatureDoesNotMatch`
  body echoes the canonical request, with the `x-amz-security-token` in it;
  the startup check logged that text.
- `ImageStyleService` still had the disk cache helpers part 1 replaced
  (`save_derivative`, `cache_path`, `has_cached`, `process_responsive` and
  others), unused.

## Survey: how comparable hosts run

| Host | Files | Database | Backups and restore | Paging | Source |
|---|---|---|---|---|---|
| WordPress VIP | "VIP File System": an external object store, replicated to other origin data centres and to S3 | One database per environment | Hourly production database backups, kept 30 days; geographic redundancy restores production in another data centre | | https://docs.wpvip.com/infrastructure/ , https://docs.wpvip.com/infrastructure/origin-servers/ |
| Pantheon | Shared filesystem (Valhalla), being replaced in 2026 by object storage behind Cloud Storage FUSE "to make backup and restore faster and more reliable" | Per-site containers, share nothing | Per-site backups | | https://docs.pantheon.io/application-containers , https://docs.pantheon.io/release-notes/2026/08/new-filesystem-launch |
| Upsun (Platform.sh) | Per-project storage in the project's region | Per project | One automated backup a day by default, kept 2 days, retention configurable; backups stay in the project's region | | https://docs.upsun.com/environments/backup.html , https://upsun.com/trust-center/security/data-location/ |
| Ghost(Pro) | Encrypted off-site backups in S3 (2015 write-up; today's stack unverified) | MySQL | | | https://ghost.org/changelog/migrating-to-digitalocean/ |
| Mastodon (self-hosters) | S3 compatible object storage, served from the site's own domain through a proxy | Postgres | | | https://docs.joinmastodon.org/admin/optional/object-storage/ , https://docs.joinmastodon.org/admin/optional/object-storage-proxy/ |
| GitLab.com | Object storage | Postgres | | Pages only on service level indicators burning the error budget fast (2% of the month in 1 hour, 5% in 6 hours); downstream pages suppressed when a dependency is the cause | https://about.gitlab.com/blog/2022/07/19/reducing-pager-fatigue-and-improving-on-call-life , https://runbooks.gitlab.com/monitoring/apdex-alerts-guide/ |
| Google SRE Workbook | | | | Multiwindow, multi burn rate alerts on SLOs: page at burn rate 14.4 (1 h, 5 min short window) and 6 (6 h, 30 min); everything slower is a ticket | https://sre.google/workbook/alerting-on-slos/ |
| AWS Security Reference Architecture | | | | Organization CloudTrail into a separate Log Archive account, bucket writable only by the trail, KMS, versioning and Object Lock | https://docs.aws.amazon.com/prescriptive-guidance/latest/security-reference-architecture/log-archive.html |
| 37signals (leaving the cloud) | Moved 18 PB off S3 to own storage | | | | https://world.hey.com/dhh/our-cloud-exit-savings-will-now-top-ten-million-over-five-years-c7d9b5bd |

What the survey settles, and this design takes:

1. **Files in object storage, served through the application.** Every host that
   scales past one machine keeps uploads in an object store (VIP, Pantheon's
   2026 move, Mastodon, GitLab). Mastodon's proxy pattern, the object store
   behind the site's own domain, is the one that keeps Trovato's access check.
2. **Managed Postgres with point in time recovery and copies elsewhere.** VIP's
   hourly backups and geographic redundancy are the high end; Upsun's one a day
   is the low end. Point in time recovery (5 minute recovery point) plus a daily
   copy to a second region is between them, at managed-service cost.
3. **Page on symptoms, through burn rates.** GitLab and the SRE Workbook agree:
   page on the user-facing error budget burning fast, never on a cause that
   heals itself.
4. **Audit logs in an account production cannot touch.** AWS SRA's log archive.
5. **The 37signals counterpoint** (owning hardware is cheaper at scale) does
   not apply at a few hundred sites run by one person, where the operating
   burden, not the bill, is the constraint. It is revisited at the growth size.

## Decisions

### 1. Region: Milan (`eu-south-1`), with Frankfurt as the backup region

| | Milan `eu-south-1` | Frankfurt `eu-central-1` |
|---|---|---|
| Latency to Italy | Same country; Milan to Frankfurt alone is about 13 ms (https://www.economize.cloud/resources/aws/latency/eu-south-1-vs-eu-central-1/). No published Italy-to-region figure was found: measure from Italy before applying (README step 1). | One border further |
| Services Trovato needs | EKS, RDS for PostgreSQL, Aurora, RDS Proxy, ElastiCache (Valkey), S3, KMS, Secrets Manager, CloudTrail, NAT all listed (https://api.regional-table.region-services.aws.a2z.com/index.json). **No `m7g` instances** (EC2 or RDS); `m8g` and `t4g` are offered. An opt-in region: enabled per account before use. | Everything, usually first |
| Price | About 1 to 3% under Frankfurt on EC2, RDS and S3; RDS Proxy 33% over ($0.024 against $0.018 per vCPU-hour); NAT $0.050 against $0.052 an hour | Reference |
| Data residency | Italy (EU) | Germany (EU) |

**Milan.** Writers and the operator are in Italy; Italian residency is a plain
answer to Italian bloggers' and the Garante's questions; it is a little cheaper;
and every service this design uses is there (the missing `m7g` is replaced by
`m8g` and `t4g`, and RDS Proxy is not used, decision 4). Readers do not see the
difference either way: Cloudflare serves them from its Italian points of
presence. Frankfurt is the **second region for copies** (database snapshots,
replicated files, the log archive): another EU jurisdiction, so no backup ever
leaves the EU, and far enough away to survive a regional event.

**A second region later (US).** One install per region, never one install across
regions: the same OpenTofu modules applied again with another `envs/` directory
(for example `envs/us-east-2-prod`, its copies in `us-west-2`), its own state
file, its own cluster, database, Redis and buckets, in its own AWS account under
the same organization so a mistake in one region cannot reach the other. A site
lives in exactly one region; Cloudflare (BG17 custom domains) points each site's
host names at its region's origin. Moving a site is export from one install and
import into another (later work, designed in [fleet.md](fleet.md):
a router maps each host to its install, so a move changes no DNS). Nothing in Trovato or the modules names
`eu-south-1`: the region, the copy region and every size are variables.

### 2. Compute: EKS with Auto Mode

| | Operations burden (first) | Cost (second) |
|---|---|---|
| **EKS Auto Mode** | AWS runs the control plane, picks and replaces nodes (Karpenter under the hood, https://aws.amazon.com/blogs/containers/announcing-karpenter-1-0), patches node OS images, replaces every node within 21 days, and manages VPC CNI, CoreDNS, kube-proxy, the EBS CSI driver and the load balancer controller. A failed node is replaced with no one awake. The human task left is the Kubernetes minor upgrade, about three a year, in daytime, with 14 months of standard support per version (https://aws.amazon.com/eks/pricing/). | $0.10/h control plane ($73/month) plus a fee of about 12% of each node's EC2 price ($0.00461/h on a `t4g.medium`) |
| EKS managed node groups | As above, but node OS updates, add-on upgrades and node group rolls are ours; Karpenter or the Cluster Autoscaler is ours to run | $73/month, no node fee |
| k3s on EC2 | Ours: control plane availability, etcd backups, certificates, node replacement, OS patching. Every one of those is a night page waiting to happen. | Cheapest: no control plane fee |
| ECS on Fargate | Least: no nodes, no cluster upgrades | About 2.5 times a `t4g.medium` for the same vCPU and memory (Fargate ARM $0.03886 per vCPU-hour and $0.00427 per GB-hour in Milan: 2 vCPU and 4 GB is $0.095 an hour against $0.038); and it discards BG10's Kubernetes manifests, and a deploy or rollback is an AWS API call, which fails the "laptop with cluster credentials alone" requirement (decision 8) |

**EKS Auto Mode.** It is the only option where both night-time failure kinds,
a node dying and a node needing a patch, are handled with no human; its cost
over managed node groups is about $10 a month at launch. Kubernetes keeps BG10's
manifests, probes and drain as they are, and keeps deploy and rollback a
`kubectl` matter. (Part 2) No managed node group fallback is built: Auto Mode
is offered in every commercial region where EKS is
(https://aws.amazon.com/blogs/aws/streamline-kubernetes-cluster-management-with-new-amazon-eks-auto-mode),
Milan included, so the fallback would be code no apply ever runs. The two
add-ons the platform needs (metrics-server for the autoscaler, the EFS CSI
driver) are made by `deploy/aws/scripts/platform.sh` after the node pool:
with no built-in pool there is no node until then, and an add-on made by
tofu would wait for one and fail the apply.

- **Node pools.** (Part 2) One pool of our own, `trovato`
  (`deploy/aws/kubernetes/platform/nodepool.yaml`), instead of Auto Mode's
  built-in `general-purpose`, which allows amd64 and every family: arm64
  only, on-demand, `t4g`/`m8g`
  (Graviton: the image is built for `linux/arm64` as well, part 2), spread
  across three availability zones. **No spot at launch.** The web pods stay
  on-demand (a write in flight on a reclaimed node is a writer's lost post),
  and the only other workloads, the migrate Job and the monthly restore drill,
  run minutes a month: a spot pool would save cents and make the drill fail on
  a reclaim, which is a false alarm. Spot is safe, and worth a second pool,
  only for batch work that retries on its own (none yet; a future export or
  reindex job).
- **Autoscaling.** A HorizontalPodAutoscaler on CPU, 3 to 4 replicas at launch
  (3 to 6 before part 3, which two zones could not hold: decision 20; 1 to 2
  asleep, decision 14), a PodDisruptionBudget of
  `maxUnavailable: 1` (part 2: `minAvailable: 1` would block every node drain
  while asleep with one replica, until Auto Mode forced it), topology spread
  across zones that prefers one server a zone and refuses to place them more
  than two apart, counting all three zones (`DoNotSchedule` with
  `minDomains: 3`: with `ScheduleAnyway` alone, consolidation could pack every
  server into one zone, and without `minDomains` the spread counts only zones
  that already have nodes, one after waking from a single node). (Part 3) It
  refused more than one apart before, which left a lost zone's servers
  pending until the zone came back; two apart lets the other zones take them;
  Auto Mode adds and removes nodes for the pods. `DATABASE_MAX_CONNECTIONS=10`
  per pod (decision 3 sizes the database for the maximum).

### 3. Database: RDS for PostgreSQL 16, Multi-AZ, no pooler at launch

**RDS for PostgreSQL over Aurora.** Aurora's strengths (failover in about 30
seconds against RDS's 60 to 120, storage that grows itself, cheap read
replicas) are worth their price for a database that needs readers or cannot
pause a minute. The network's readers are served by Cloudflare; a minute of
failover delays writes, which retry. RDS Multi-AZ is one standby billed with
the instance ($0.145/h for `db.t4g.medium` in Milan); Aurora's equivalent is
two instances ($0.081/h each) plus I/O charges or the I/O-Optimized premium.
RDS is also plain Postgres: `pg_dump`, `pg_restore` and the restore drill work
the same against RDS, the CI database and a self hoster's server. Aurora stays
the named upgrade at the growth size if failover time ever matters more than
it does now.

- **Version 16**, the version CI tests on (`.github/workflows/ci.yml`), so
  production never runs a Postgres the tests have not.
- **Multi-AZ** (one synchronous standby, automatic failover). A failover heals
  itself: it is a morning item, not a page.
- **Sizes.** Launch: `db.t4g.medium` (2 vCPU, 4 GiB), 50 GB `gp3` with storage
  autoscaling to 200 GB. Growth: `db.m8g.xlarge` (4 vCPU, 16 GiB), 500 GB.
- **Point in time recovery.** Automated backups kept 14 days (recovery point
  about 5 minutes); daily snapshots by AWS Backup, copied to Frankfurt
  (decision 10).
- **Connection pooling: none at launch, PgBouncer when needed, never RDS Proxy.**
  Four pods at most times ten connections is 40, plus the migrate Job's few;
  `db.t4g.medium`'s `max_connections` default is about 400 (RDS derives it
  from memory), and `db.m8g.xlarge`'s about 1,700. A pooler adds a moving part
  for no gain until pods times pool size passes about 60% of
  `max_connections`: about 25 pods at launch size, about 100 at growth size,
  more than either needs. If that is ever reached, the answer is PgBouncer 1.21 or later in transaction mode with
  `max_prepared_statements` set, as a two-replica Deployment: sqlx prepares
  statements, which pins every RDS Proxy connection to one client and removes
  the multiplexing it is paid for. `trovato migrate` connects to RDS directly
  either way, because its lock is a session-level `pg_advisory_lock`.
- **Maintenance windows in Italian daytime** (RDS and ElastiCache, Tuesday
  10:00 to 11:00 Europe/Rome), so a patch failover that runs long pages during
  the day.
- **Parameters.** A parameter group with `rds.force_ssl = 1`,
  `log_min_duration_statement = 1000`, `idle_in_transaction_session_timeout =
  60000`, `statement_timeout = 0` (Trovato sets its own per statement) and
  `shared_preload_libraries` left at the default (`pg_stat_statements`).
  `pgvector` is available on RDS 16; the migrate Job runs as the database owner
  so `CREATE EXTENSION vector` succeeds. (Part 2: the pods act as the owner
  too; see the next item.)
- **One instance, a database per site** (part 2, decision 15). Each site has
  its own database, owner role (`<site>_owner`, the migrate Job's) and app
  login (`<site>_app_a`, rotation adds `_b`), made by
  `deploy/aws/kubernetes/dba/create-site.sql` as the RDS master user. The
  decision's "pods run as a role that owns nothing" was wrong for Trovato,
  which runs DDL while it serves: field index reconciliation
  (`gather/field_index.rs`, at startup, on a field or gather save, on every
  cron run) creates indexes, statistics and functions, and enabling a plugin
  creates its tables. A role with row rights alone would fail all of those.
  So the app login is a member of the owner and `SET ROLE`s to it at login:
  everything, whoever creates it, is the owner's, and rotation from `_a` to
  `_b` changes no ownership. The two logins exist for rotation, not to fence
  the servers off from the schema. What separates sites is that each role
  can `CONNECT` to its own database only (`REVOKE ALL ... FROM PUBLIC`), and
  neither can create a database or a role.
  `deploy/aws/scripts/test-create-site.sh` proves it in CI against
  PostgreSQL 16 with a master user that, as on RDS, is not a superuser: the
  script runs and reruns, the app acts as the owner, owns what it creates,
  indexes a migrated table, replaces a function, adds statistics, the `_b`
  login alters what `_a` made, and no role reaches another site's database.
  The first version of the script fails it ("permission denied for schema
  public"). Before CI, `trovato migrate` as the owner was run locally and
  applied every kernel and plugin migration. The connection budget above is per site: pods times ten, summed over
  the sites, against one `max_connections`.
- **Verified TLS** (part 2): `rds.force_ssl = 1`, and every URL says
  `sslmode=verify-full` against the region's RDS certificate bundle, mounted
  from the `rds-ca` ConfigMap, so a server elsewhere answering for the host
  name is refused.

### 4. Redis: ElastiCache for Valkey, primary and replica with failover

**Valkey**, the open source continuation of Redis that ElastiCache prices 20%
under Redis OSS ($0.0288/h against $0.036/h for `cache.t4g.small`), wire
compatible with the `redis` and `fred` clients Trovato uses. Launch: one
`cache.t4g.small` primary and one replica in another zone, automatic failover,
in-transit encryption and an AUTH token. Growth: `cache.t4g.medium`.

What Trovato loses if Redis restarts empty, and why that is acceptable:

| Kept in Redis | Lost on an empty restart | Acceptable because |
|---|---|---|
| Sessions | Everyone signed in is signed out | Readers never sign in; writers sign in again. A failover to the replica keeps them; only losing both nodes empties it. |
| Rate limit counters | Reset to zero | A minute's limits restart; no harm. |
| Shared cache and `cache:gen` | Cold cache; every server sees the generations change and clears its own caches | Postgres answers until the cache refills; Cloudflare still serves readers. |
| Cron locks | Released | The next run takes the lock; cron work is idempotent by design (BG10, B178). |

So Redis is rebuildable: no backup is restored into it (decision 10), and its
loss is a morning item unless writes fail with it.

(Part 2) One replication group for every site: each site has its own logical
database (`redis_db` in the site's entry, `rediss://.../<n>`), so one site's
keys never meet another's. Sites share the AUTH token, which is acceptable
because a site's servers already share the cluster, its nodes and its network;
a site that must not trust the others gets its own install. Clients connect
with TLS (`rediss://`, decision 18), verified against the system roots, which
sign ElastiCache's certificates.

### 5. Files: an S3 `FileStorage` (built in part 1)

`S3FileStorage` (`crates/kernel/src/file/storage.rs`) implements the same trait
as `LocalFileStorage`, for any S3 compatible store: AWS S3, MinIO (CI and local),
and the S3 APIs other providers offer to self hosters. Chosen by
`FILE_STORAGE=s3` with `S3_BUCKET`, `S3_REGION`, optionally `S3_ENDPOINT`,
`S3_PREFIX` and `S3_ALLOW_HTTP`; `FILE_STORAGE` unset or `local` keeps the
directory, so single server and self hosted installs work exactly as before.

- **URIs do not change.** Every backend stores a file under the URI it always
  had, `local://<key>`: the scheme names the site's file store, not the medium.
  No `file_managed` row, file field or item body is rewritten when a site moves
  to a bucket. The move can be repeated while writes are stopped, and undone
  only before the first upload or delete on the bucket (after that the
  directory holds files deleted since, which would be served with no row).
- **Served through Trovato, never from the bucket.** `public_url` stays
  `FILES_URL/<key>`. Every request reaches `/files/`, which checks access first
  and sends the `public, max-age=604800` header only for what an anonymous
  visitor may fetch; Cloudflare keeps a copy of exactly those. Private files are
  served only after the access check, `private, no-store`. No signed URLs: a
  signed URL is a bearer token a reader can forward, valid until it expires, and
  would move the access check from Trovato to whoever holds the link. The
  bucket is **never public**: Block Public Access on, ACLs disabled (bucket
  owner enforced), and a bucket policy that denies any request without TLS
  (`aws:SecureTransport = false`) and denies every principal whose
  `aws:PrincipalArn` is not on a named list: the web role, the replication
  role, the drill role and the break-glass admin role (as built in part 2:
  the web role, the replication role, the admins' Identity Center role and
  the management account's access role; one bucket per site). The bucket (or prefix)
  holds only Trovato's files: an object with no `file_managed` row is served as
  an unmanaged file to anyone the route allows (unless `SERVE_UNMANAGED_FILES`
  is set to `false`, below), so nothing else may be put there. One bucket per
  install: the web role can list the whole bucket
  (below), so a bucket shared by several sites would let each list the
  others' key names. A derivative is
  served only while its original is stored, so a deleted private image's
  leftover derivatives never become public.
- **Image styles in S3 too.** Derivatives are read and written through the trait
  at `local://styles/<style>/<path>` (`services::image_style::derivative_uri`),
  so one server makes a derivative and every server serves it. With a directory
  that is the same file the disk cache always used. The `/files/` route still
  never serves the `styles/` tree; only the image style route does, after
  checking access against the original.
- **Not found is a type.** Both backends return `StorageNotFound` for a missing
  file, and `is_not_found` recognises it (and an I/O `NotFound`), replacing the
  text match that never matched.
- **Local writes are atomic.** `LocalFileStorage::write` writes a temporary file
  beside the target and renames it, so a reader on any server sees the old
  bytes or the new, as S3 guarantees. Its key check also refuses `.`, empty
  components and a leading `/` (which `Path::join` treats as absolute), as the
  S3 backend does.
- **Startup check for both.** `FileStorage::check_usable` writes, reads back
  and deletes a uniquely named object. On a definite answer (no such bucket,
  denied, wrong region) the server refuses to start, naming the bucket or
  directory; a store that does not answer is logged and the server starts
  (below), so a clean rollout is not proof the bucket works: the status report
  runs the same check.
- **Migration: `trovato files migrate-to-s3`.** Copies every regular file under
  `UPLOADS_DIR` (or `--from`) into the configured bucket under the same key,
  `--parallel` at a time. Each copy is read back and compared by SHA-256; a file
  the bucket already holds with the same SHA-256 is skipped, so an interrupted
  or partly failed run is finished by running it again (with writes stopped, which means every server scaled to zero and
  nothing calling `/cron`, since maintenance mode still lets administrators
  and cron delete files: a rerun after the switch would bring back files deleted since, with no
  row, and so public). Symbolic links are not
  followed (one could name a file outside the directory), and Trovato's own
  sentinel and temporary files are skipped. Nothing is deleted on either side:
  the directory is the way back only until the first upload or delete on the
  bucket. Exits nonzero, listing each file, if
  any was not copied.
- **Credentials are never Trovato settings.** The client reads the standard AWS
  sources: EKS Pod Identity (`AWS_CONTAINER_CREDENTIALS_FULL_URI`), IRSA web
  identity, the instance role, or `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY` for
  a self hosted store. On the hosting network there is no static key: the pod's role
  is short lived and rotated by AWS. The client's `Debug` prints only the bucket
  and prefix, and errors name the bucket, never a credential.
- **No credentials stops the start** (part 2). Before its write check the
  startup check asks the credential chain for credentials
  (`FileStorage::check_credentials`, 5 seconds). No source at all, a Pod
  Identity agent that refuses or does not answer: each is a definite answer,
  and the server exits naming the bucket and the fix ("give the service
  account a Pod Identity association"), instead of starting as if S3 were
  down. A pod with no association is a mistake in the deploy, never an
  outage; an outage of the Pod Identity agent itself is a node fault that
  Auto Mode replaces. `check_usable`, which the status report runs, asks
  first too.
- **S3's answer never reaches a log whole** (part 2). Every S3 error is
  wrapped in `S3RequestFailed`, whose text is `redact_s3_text` of the
  original: each response body is replaced by S3's `Code: Message` (or
  "response body withheld"), and any `x-amz-security-token`, `X-Amz-Signature`
  or `Signature` value left is replaced by `[redacted]`. A
  `SignatureDoesNotMatch` body repeats the request it was given, session token
  included; the test serves exactly that body and checks the printed output.
- **Failures are reported quickly:** 5 seconds to connect, 30 to finish, and a
  failed request retried at most three times while less than ten seconds have
  passed (so a hung request is one 30 second attempt). A request is waiting; a
  store down for longer is better reported than hidden. At startup a definite
  answer (no such bucket, access denied, other bytes read back) stops the
  server, which fails a deploy with a bad setting; a store that cannot be
  reached at all, or does not answer within 8 seconds (inside the liveness
  probe's budget), is logged and the server starts anyway
  (`StoreUnreachable`), so a pod restarted during an S3 outage serves reads
  and other writes instead of crash looping. Only no answer at all and a 5xx,
  408 or 429 count as unreachable: a wrong region's redirect or a 400 is a
  definite answer, so a missing `S3_REGION` fails the deploy rather than
  starting a site whose every upload fails. Uploads fail
  until the store returns, which is rule 1's business if it lasts.
- **Style names are machine names.** The image style route accepts only
  `[A-Za-z0-9_-]` for the style and holds the original's path to the `/files/`
  route's own rules. A style of `w400%2F2026%2F11` (axum decodes `%2F`) or an
  original of `styles/w400/...` would otherwise reach a private image's real
  derivative while the access check ran on a path naming no file. This was
  already reachable on `main` through the disk cache; part 1 closes it.
- **Trovato's working names are never served:** `/files/` refuses
  `.trovato-write-check-*` and a local write's `.trovato-tmp-*`.

**The crate: `object_store` 0.14** (Apache Arrow project; used by Arrow, Delta
Lake and InfluxDB). Nothing in the workspace speaks S3, and the standard set has
no S3 client. Built with `default-features = false` and
`aws-base, reqwest, aws-lc-rs`, and TLS comes from `reqwest` 0.13 with rustls on
`aws-lc-rs`, which the kernel also enables for OTLP export. It adds a handful of small
crates (`quick-xml`, `crc-fast`, `md-5`, `humantime`), against about a hundred
for the AWS SDK (`aws-sdk-s3` with `aws-config`, which brings its own HTTP and
TLS stack). Writing a SigV4 client by hand was rejected: signing is small, but
the credential providers (Pod Identity, IRSA, container and instance roles,
their refresh) are security code better taken from a maintained library.

**What still needs a shared directory.** The Pagefind index
(`PAGEFIND_OUTPUT_DIR`) is written by the server whose cron run takes the lock
and served from disk by every server. It is derived data, rebuilt from Postgres,
a few megabytes per site. At launch it stays on a small EFS volume (managed,
multi-AZ, `ReadWriteMany`, through the EKS EFS CSI add-on; about $0.33 per GB
a month); moving it into the file store is a named follow-up, not part of
BG16.

**Streamed reads, `Range`, imports onto the bucket, and `SERVE_UNMANAGED_FILES`
(B291, follow-up to part 1).** Four gaps part 1 left:

- `FileStorage::read` returned the whole file; serving and the image style
  route buffered it before sending a byte, so many concurrent downloads at the
  10 MB upload limit held real memory, and nothing answered a `Range` request
  (no seeking in audio or video). `FileStorage::read_stream` now streams
  instead, on both backends, and answers a single `bytes=a-b`, `a-` or `-n`
  with `206` and `Content-Range`, and a range past the end with `416`. Access
  is still decided before a byte is read, on every path. `read` stays, for the
  callers that need the whole file anyway (image processing, migration, the
  upload and config import validation path).
- `file` import records (`import/file.rs`) no longer need files in a local
  directory, resolving the caveat this section used to carry: they are read
  through the site's own `FileStorage`, so a migration can copy a site's files
  straight into the bucket and import directly onto it, with no local
  directory, and no second copy, ever involved. On a local directory the same
  symlink containment check runs as before; the shape check (no absolute path,
  no `..`) applies to both.
- A ported site is exactly the case the previous paragraph's "an object with
  no `file_managed` row is served as an unmanaged file to anyone the route
  allows" sentence, above, was written for: a migration's copy and its
  importer's `file` records do not land atomically, so between them (or on a
  migration that never finishes registering everything) some objects in the
  bucket have no row. `SERVE_UNMANAGED_FILES=false` makes `/files/` and a
  derivative refuse any such path, `404`, before storage is read; the default,
  `true`, keeps every existing site serving exactly as it does today. A
  ported site sets it to `false` until the import is complete, then back to
  `true`.

### 6. Secrets: Secrets Manager through External Secrets, Pod Identity per service

- **Names** (part 2). With several sites (decision 15) the names below are per
  site, `trovato/<site>/db-app`, `db-migrate`, `app-keys`, `stripe` and
  `cloudflare`, and two are shared by every site, `trovato/shared/redis` and
  `trovato/shared/mail`. Each site's External Secrets store assumes that
  site's own `trovato-secrets-<site>` role, which reads `trovato/<site>/*` and
  the two shared secrets only; the controller's own role can do nothing but
  assume `trovato-secrets-*` roles. A site's store, as rendered, reads only
  that site's secrets. This is a boundary between sites' configuration, not
  between people: anyone who can write a `SecretStore` in any namespace can
  name another site's role, and the controller would assume it. Only the
  admins can write one (sites run no tenant code with Kubernetes rights), and
  a site that needs a boundary against the others' operators gets its own
  install.
- **Where.** AWS Secrets Manager, one secret per concern ($0.40 a month each):
  `trovato/db-app` (the app role's password, the URL built from it),
  `trovato/db-owner` (the migrate Job's role; the RDS master password is
  managed by RDS itself, `manage_master_user_password`), `trovato/redis`
  (AUTH token), `trovato/stripe`, `trovato/mail`, `trovato/cloudflare`, and
  `trovato/app-keys` (session, signing and `METRICS_TOKEN`/`HEALTH_TOKEN`).
  Nothing secret is in the repository, an image, a tofu variable file or the
  state: tofu creates each secret empty, and values are written only by the
  rotation script (state holds the secret's name, never its value).
- **How pods get them.** External Secrets Operator (CNCF; Helm chart pinned by
  version) syncs each into a Kubernetes Secret the Deployment reads, and
  refreshes it hourly. Chosen over the Secrets Store CSI driver because a
  rotated value reaches pods as an ordinary Secret change, which a rollout
  restart picks up, with no volume mounts to reason about.
- **Least privilege per service (EKS Pod Identity).** `trovato-web`:
  `s3:GetObject`, `s3:PutObject` and `s3:DeleteObject` on
  `arn:aws:s3:::<files-bucket>/files/*` (the hosting network runs with `S3_PREFIX=files`,
  so nothing written outside `files/` is ever served), and `s3:ListBucket` on the
  bucket with no condition (the hosting network has one bucket per install, so it
  lists only its own keys; without `ListBucket` S3 answers a missing key with
  403 rather than 404, which Trovato reports as a store failure, and a
  `s3:prefix` condition probably does not help because a GET carries no
  prefix: part 2 proves against a real bucket that a missing key answers 404
  under the role), `kms:GenerateDataKey` and `kms:Decrypt` on the bucket's key only,
  and `secretsmanager:GetSecretValue` on its own secrets; no `s3:*`, no bucket
  policy or ACL action. `trovato files migrate-to-s3` runs as a one-off Job
  under the same role. `trovato-migrate`: read `db-owner` only. `external-secrets`: read `trovato/*` only. The drill
  role: restore into and delete `drill-*` instances only. No pod has any
  permission over IAM, KMS key policy, backups or logs. Every Pod Identity
  role trusts this account's cluster only: `aws:RequestTag/eks-cluster-arn`
  must be the cluster's ARN, the session tag AWS documents for limiting the
  clusters that may use a role
  (https://docs.aws.amazon.com/eks/latest/userguide/pod-id-role.html), so an
  association made on another cluster in the account gets nothing (round 6;
  proved by the first pod in scratch, README).
- **The provider can be breached.** No long lived key anywhere but one: pods use Pod
  Identity; CI reaches AWS through GitHub OIDC (`token.actions.githubusercontent.com`)
  assuming a role whose trust policy names this repository and the `main`
  branch or a `production` environment, for one hour; people use IAM Identity
  Center, which issues short lived sessions. A CI check (part 2) fails any
  workflow file that contains an AWS access key ID (`AKIA`/`ASIA` followed by
  16 characters) or passes `aws-access-key-id` to an action. The CI test MinIO
  uses credentials made at random per run by `scripts/ci-start-minio.sh`, never
  written into a workflow.
- **(Part 3) Mail goes through Postmark, outside AWS.** Each site sends through
  the kernel's `trovato_mail_postmark` plugin
  (`SLOT_MAIL_TRANSPORT=plugin:trovato_mail_postmark`,
  [mail slot](../deployment/mail-slot.md)), an HTTPS call to
  `api.postmarkapp.com`. Milan has no SES SMTP endpoint, so SES could not send
  from this region at all without the API transport nobody has written.
  Postmark costs $15 a month for 10,000 mails, then $1.80 for each further
  1,000 (https://postmarkapp.com/pricing).
  - *The token* is one per install, in `trovato/shared/mail`.
    `init-secrets.sh` takes it from a prompt or a file, never an argument.
    External Secrets gives it to each site as the variable a config export
    names (`TROVATO_SECRET_VARIABLE_PLUGIN_TROVATO_MAIL_POSTMARK_SERVER_TOKEN_VALUE`).
  - *The order.* A server refuses to start on a mail plugin that is not
    enabled, so `deploy.sh` runs a mail Job after the migrations and before
    the first server: it enables the plugin and imports the token through its
    `env:` reference.
  - *Rotated* by `rotate-postmark-token.sh`: a Postmark server takes up to
    three tokens at once, so the new one is stored and in use everywhere
    before the old one is deleted. No server restarts.
  - *What a leaked token can do* is send mail as the install's own verified
    domains, from anywhere: unlike the SES key it is not tied to an address.
    Postmark's activity page shows every message.
  - *SES stays, off by default* (`ses_enabled`), for bulk mail later. The
    module is small and tested, and rebuilding it would cost more than the
    variable does. With it off there is no `trovato-ses-smtp` user, no
    identity, no page on the key and no SMTP egress. The two items below hold
    only for an install that turns it on.
- **With `ses_enabled`: one long lived key, the SMTP key.** Over SMTP, SES
  takes SMTP only with a password derived from an IAM user's access key, so
  `trovato/mail` holds the one key that does not expire. It is held down
  instead: the IAM user `trovato-ses-smtp` has no console password and one
  inline policy, `ses:SendRawEmail` from the site's verified sending
  identity only, with `aws:SourceIp` limited to the NAT gateway's address,
  so a leaked password sends mail from the hosting network's own network or not at
  all; SES sending limits and the bounce and complaint alarms (morning items)
  cap what it could do. Rotation creates the second key as the rotation role,
  and the `CreateAccessKey` page excludes exactly that role and user, so a
  routine rotation pages no one while any other `CreateAccessKey` still does.
  The way to no long lived key at all is an SES API transport (`SendEmail`
  with the pod's role), a change to Trovato's mail sender left for later.
- **(Part 2) The SMTP key stays, documented and watched, rather than replaced
  by role-based sending.** Role-based sending needs an SES API transport in
  Trovato's mailer, with its own signing and retry code and its own tests: a
  kernel change in a part about infrastructure, for one key that is already
  confined. What is built instead:
  1. *Confined.* The user `trovato-ses-smtp` (`deploy/aws/modules/mail`) may
     call `ses:SendRawEmail` only, only from the NAT gateway's address
     (`aws:SourceIp`), only from the install's verified identities, and is
     explicitly denied every other action. A leaked password works from
     inside the cluster's network or not at all.
  2. *Watched.* SES does not record SMTP sends in CloudTrail
     (https://docs.aws.amazon.com/ses/latest/dg/logging-using-cloudtrail.html),
     so "use outside the cluster" cannot be seen as an SMTP send from another
     address; the SMTP endpoint refuses it (1). What CloudTrail does record is
     any AWS API call signed with the key: the key has no reason to make one,
     so every such call pages (`smtp-key-used-on-an-api`), read-only calls
     included (the rule takes all management events, not only writes), in
     every region the install watches: Milan, Frankfurt and us-east-1. A
     call in a region nobody watches is not seen. It is still refused,
     since the key may do nothing but send from the NAT gateway's address. Bounce and complaint rates are
     morning items (part 3).
  3. *Rotated.* Every 90 days, and at once after any page in (2), by
     `deploy/aws/scripts/rotate-smtp-key.sh` (README, Rotating the SMTP
     key): a second key, the derived password into `trovato/shared/mail`,
     each site synced and rolled, then the old key deleted. The `CreateAccessKey` by an admin is a morning
     item, as any IAM change by an operator is.
- **Rotation in one command with no downtime** (`deploy/aws/scripts/rotate-secrets.sh`,
  later work), every secret in turn:
  - database: two app roles (`trovato_app_a`, `trovato_app_b`); the one not in
    use gets a new password, the secret switches to it, pods roll one at a
    time, then the old role's password is changed. Connections already open
    keep working throughout (the alternating users pattern AWS documents for
    Secrets Manager rotation);
  - Redis: ElastiCache's `ROTATE` strategy accepts the old and new AUTH tokens
    together until the pods have rolled, then `SET` retires the old one;
  - Stripe, Cloudflare: a new key from the provider's API (Stripe's
    rolled key keeps the old one valid for a set time; Cloudflare tokens are
    rolled by API), stored, pods rolled, old key revoked. Mail's token (and
    the SES key, where it is on) has a script of its own already (above);
  - session and signing keys: a new key is added beside the old, pods roll,
    and the old is removed after the session lifetime.
  Its drill, also later work, runs it end to end against a local Postgres, Valkey and
  MinIO while a load generator sends requests, and counts failed requests:
  the pass mark is zero.

### 7. Audit trail: a log account production cannot touch

- **AWS Organizations** with: a management account (billing, Identity Center,
  nothing else), a `log-archive` account, and one account per region install
  (`prod-eu`, later `prod-us`).
- **CloudTrail organization trail**, all regions, management events plus S3
  data events for the files and backup buckets, delivered to a bucket in
  `log-archive` (Frankfurt): versioned, KMS encrypted with a key owned by that
  account, **S3 Object Lock in compliance mode, 400 days** (at least a year,
  plus room), a bucket policy that allows only the trail to write and denies
  every delete. No role in a production account has any permission in
  `log-archive`: a breach of production cannot erase its own tracks
  (AWS SRA, Well-Architected FND05-BP03).
- **GitHub audit log, git events included.** GitHub keeps git events (clone,
  fetch, push) only 7 days (https://docs.github.com/en/enterprise-cloud@latest/admin/monitoring-activity-in-your-enterprise/reviewing-audit-logs-for-your-enterprise/using-the-audit-log-api-for-your-enterprise),
  so they are **streamed**, not fetched later, to an S3 bucket in `log-archive`
  with the same Object Lock, GitHub authenticating with OIDC (no stored key).
  Audit log streaming is an Enterprise Cloud feature: the repository moves to
  an organization on GitHub Enterprise Cloud ($21 per user a month, two users),
  a cost named in the table below and a step for Jeremy.
- **Alerts on unusual IAM activity** (page now, decision 11): EventBridge rules
  on the trail for root sign-in, `CreateUser`, `CreateAccessKey` (except the rotation role's
  on `trovato-ses-smtp`, above),
  `CreateLoginProfile`, any `Attach*Policy`/`Put*Policy`/`CreatePolicyVersion`,
  and changes to the trail, the log bucket or a backup vault; and GuardDuty for
  access from unusual networks and anomalous API use (findings of high
  severity page; medium are morning items).

### 8. Deploy and recovery without a vendor console

- **Deploy and rollback are `kubectl` only.** `deploy/aws/scripts/deploy.sh
  <image digest>` runs the migrate Job and then sets the Deployment's image;
  `rollback.sh` redeploys the previous image (the one `deploy.sh` recorded in
  the `trovato.io/previous-image` annotation, not `kubectl rollout undo`,
  which a restart would defeat; or a named digest), as BG10's upgrade
  procedure does. Neither calls the AWS CLI, the console or any provider API.
  The kubeconfig `platform.sh` writes does (`aws eks get-token`); the
  break-glass one below does not.
- **Break glass.** Each of **two named admins** (Jeremy and a second person
  Jeremy names, README step 2) holds:
  1. an IAM Identity Center user with a hardware security key, for the normal
     path;
  2. (part 3) a break-glass kubeconfig for a Kubernetes service account of
     their own, bound to deploy and rollback rights in the sites' namespaces
     only, with a token valid 30 days, made again each month by
     `scripts/break-glass.sh` and kept in the admin's password manager.
     Kubernetes validates it itself, so it works when Identity Center, STS or
     the console do not. It reads no Secret; but whoever may start a pod in a
     namespace can have that pod read one, so it is kept like the site's own
     secrets. The token is a Secret of the type
     `kubernetes.io/service-account-token`, which has no expiry of its own
     (https://docs.aws.amazon.com/eks/latest/userguide/service-accounts.html):
     making a new one deletes the last, and an hourly job in the cluster
     deletes any older than 30 days. One asked for with an expiry would need
     no job, but the API server cuts what it is asked for to its own limit,
     which EKS does not document and users report as 24 hours;
  3. the root user: (part 2) only the management account has root
     credentials (password in the password manager, a hardware security key,
     no access key). Member accounts have none at all: centralized root
     access (`aws_iam_organizations_features`, `RootCredentialsManagement`
     and `RootSessions`,
     https://docs.aws.amazon.com/IAM/latest/UserGuide/id_root-user.html#id_root-user-access-management)
     lets the management account take a root session in a member account
     for one task, such as deleting a bucket policy that locks everyone out.
     No organization policy denies root, because that session is the way
     out of such a lock. Any root use pages (decision 7).
  The break-glass path is exercised by the quarterly drill in the on call
  guide, by each admin, so recovery never waits on one person.

### 9. Build supply chain

- **Pinned base images.** `Dockerfile` `FROM` lines name a digest
  (`rust:1-bookworm@sha256:...`, `debian:bookworm-slim@sha256:...`), updated by
  a pull request, never silently. Part 2 makes the change and adds a CI check
  that refuses an unpinned `FROM`.
- **Mirrored inputs.** (Part 2) One ECR pull-through cache rule, for ECR
  Public (`ecr-public` prefix), which mirrors the Docker official images the
  Dockerfile uses at the same digests (`public.ecr.aws/docker/library/...`);
  Docker Hub and GHCR rules would need a stored registry credential each, a
  long lived secret for no gain. The Dockerfile's `ARG BASE_REGISTRY`
  (default `docker.io/library`) switches a build to the mirror with the
  same pinned digests (README, Building when an upstream is down). Rust crates: each release
  build also pushes a `trovato-builder:<Cargo.lock hash>` image with the
  dependency sources fetched (`cargo fetch`, the cargo-chef layer the
  Dockerfile already has); an emergency build uses it with `--offline`, so a
  crates.io or GitHub outage cannot block a fix. (Part 3) As built:
  `docker-publish.yml` copies each `v*` release, digest unchanged, from GHCR
  into `trovato/release`, and pushes the builder (arm64, the toolchain and
  every crate `Cargo.lock` names) to `trovato/builder:<hash of Cargo.lock>`
  when that lock file has none. It takes the push role with GitHub's own
  token, and does nothing until the repository's variables name the role. A
  build with `--build-context chef=docker-image://<builder>` fetches no crate.
- **Known good images kept.** ECR lifecycle: keep the last 30 release images
  and every image tagged `known-good-*` (the deploy script tags an image
  `known-good-<date>` after it has served an hour without a page), expire
  untagged images after 14 days. A known-good image keeps its `v*` tag too,
  so its own rule comes first: ECR never expires an image a higher-priority
  rule selects
  (https://docs.aws.amazon.com/AmazonECR/latest/userguide/LifecyclePolicies.html#lp_evaluation_rules),
  and that rule expires one only past 1,000 of them. Images are referenced by
  digest, tags are immutable.

### 10. Backups and restore

| What | How | Recovery point | Recovery time |
|---|---|---|---|
| Database, an error or bad migration | RDS point in time restore to a new instance, then switch the Secret | 5 minutes | 30 to 60 minutes at launch size (measured by the drill) |
| Database, region lost | AWS Backup daily snapshot, copied to a Frankfurt vault with **Vault Lock in compliance mode** (35 days), so a compromised production account cannot delete it | 24 hours | 4 hours: `tofu apply` of the same modules in Frankfurt, restore, DNS |
| Files | S3 versioning (noncurrent versions kept 90 days) and replication to a Frankfurt bucket, itself versioned, **with delete marker replication on** | Minutes (replication) | Minutes: point the pods at the replica, or copy back |
| Redis | Not backed up: rebuildable (decision 4) | | Minutes (a new node) |
| Infrastructure | The repository and the tofu state (versioned bucket) | | `tofu apply` |

- **Files and rows must agree.** An object with no `file_managed` row is
  served to anyone as an unmanaged file, so every restore keeps the bucket no
  larger than the database. The replication rule replicates delete markers
  (S3 leaves them out by default), or the Frankfurt copy would still hold
  every file ever deleted and serve them all once the pods point at it;
  pointing at it also needs the web role on the replica's bucket policy, its
  KMS key and `S3_REGION=eu-central-1`. A database point in time restore
  puts the files back as they were at the restore time, from the bucket's
  versions: delete markers newer than that time are removed (files deleted
  since come back with their rows), a key overwritten since gets back the
  version current then, and only keys that did not exist then are deleted
  (their versions stay, outside what is served, for 90 days). Nothing is ever
  moved to another key under `files/`, which would be served with no row.
  Matching the times is not enough: an upload writes its bytes before its
  row, so a restore point between the two holds an object with no row (and
  a failed delete keeps both, by design). Before the site reopens the runbook
  therefore lists the restored bucket against the restored `file_managed`
  table and deletes every key under `files/` that no row names (a
  derivative, `styles/<style>/<path>`, counts as named when its original
  is), printing what it removed; the drill checks that a restore leaves no
  such key. In normal running an upload whose row fails takes its bytes back
  out (`FileService::store`).
  Failing over to the Frankfurt copy is one way: uploads and deletes made
  there exist only there, so the way back is a copy from Frankfurt to Milan
  with the servers scaled to zero, never a plain switch of `S3_REGION`.
  Versioning leaves a delete marker for every deleted object (and every
  startup check), so the lifecycle rule on both buckets also expires delete
  markers with no noncurrent version left (`ExpiredObjectDeleteMarker`).
- **Targets (part 3).** Recovery point 5 minutes, which is RDS's own ("typically
  within the last 5 minutes", https://aws.amazon.com/rds/features/multi-az/),
  and recovery time 60 minutes, the top of the
  table's range. The drill fails when the copy takes longer than the hour, or
  when the latest restorable time is more than 10 minutes old. Between 5 and
  10 it says that the target was missed and passes: RDS ships its log every
  five minutes, so one late upload explains it.
- **The restore runbook** ([restore-runbook.md](../deployment/restore-runbook.md),
  part 3) gives each row's literal commands.
- **The restore drill** (`deploy/aws/scripts/restore-drill.sh`, part 3)
  restores the latest recovery point into a throwaway copy (a `drill-*`
  RDS instance and a separate `drill` bucket that production's web role cannot
  read and production never serves, on the on-demand pool), runs
  `trovato migrate --status` and smoke tests (`/health/ready`, the newest
  published page, a private file refused anonymously and served to an admin,
  no stored file without a row), prints the measured restore time, and deletes
  the copy. It is scheduled monthly (a Kubernetes CronJob), and the same
  script runs end to end against a local Postgres and MinIO in CI. As built:
  - The copy is made in the production account, not in `trovato-scratch`: a
    point in time restore works only where the automated backups are. The
    restored site and its Valkey are sidecars of the drill's own pod, so
    nothing else reaches the copy and it goes with the pod.
  - The drill's role may read the bucket's versions and write only to the
    drill bucket, and may delete only instances named `drill-*` that carry the
    tag a drill gives its copy. A drill deletes its own copy, and one an
    earlier drill left more than four hours ago; beside a newer one it does
    not start. It uses the site's own database roles, never the RDS master.
  - Mail, messages, jobs and timers waiting at the restore point are deleted
    from the copy before it starts, and it has no mail provider, so it repeats
    nothing the real site did.

### 11. Alerting: SLOs, and who gets woken

**SLOs** (30 day windows):

| SLO | Target | Measured from |
|---|---|---|
| Writes and admin available | 99.5% of `POST`/`PUT`/`DELETE` and `/admin` requests answer without a 5xx | `http_requests` by method, route and status (BG14) |
| Writes and admin latency | 95% under 1 second | `http_request_duration_seconds` |
| Reads served from cache | 90% of reader page views are Cloudflare cache hits | Cloudflare analytics (a dashboard, not a page: a low hit rate costs money, not readers) |

**Page now** (Pushover emergency priority: repeats until acknowledged):

1. Writes failing: the availability SLO burning at 14.4 times over an hour and
   (part 3) over three minutes, for ten minutes on end: a failover that healed
   in two must page nobody, on a quiet site either (2% of the month's budget
   in an hour), and at least 20 failed
   requests in that hour (so a handful of failures among the few writes of a
   night is a morning item), or the external check
   of `/health/ready` failing from two locations for 10 minutes, checked both
   through Cloudflare and at the origin directly: a failure through Cloudflare
   alone is Cloudflare's outage, which no one here can fix, and is a morning
   item with a status page note. This is the "all writes failing for more
   than N minutes" rule, with N = 10. Neither request counts nor
   `/health/ready` see a write path failing while no one writes (a lost
   bucket permission at night), so a third input fires it on its own: a
   write probe, which every minute writes, reads back and deletes
   a row in Postgres and an object in the file store (the startup check's
   steps) and exports `trovato_write_probe_ok` (1 or 0, per store); rule 1
   also fires when it is 0 for 10 minutes on every pod. It needs no user
   traffic. (Part 3) Each server probes (`WRITE_PROBE=true`), not one cron
   task: a server whose own mount or credentials broke has to say so itself.
   A site with no ready server for 10 minutes pages too: its probes are gone
   with its servers, and the outside checks ask the main host only. On a quiet
   site, where most minutes have no write, the rule looks at half an hour
   instead of three minutes, so it takes about 20 minutes there.
2. Data loss risk: database free storage under 5% with autoscaling at its
   maximum. (Uploads failing count toward rule 1: they are writes.) (Part 3)
   An RDS instance that is not available for 10 minutes has no page of its
   own: the probe and the readiness check both fail then, so rule 1 always
   covers it and a second page would say the same.
3. Backups failing: no new AWS Backup recovery point in 48 hours (two missed
   days, not one late job), or point in time recovery disabled. Paged in
   daytime only (normal priority, which keeps quiet hours): point in time
   recovery covers the night.
4. Certificate or DNS: trovato.site not resolving, or the origin's TLS
   handshake failing, from the external checker for 10 minutes. A failure
   seen through Cloudflare only (its DNS or edge certificate) is a morning
   item with a status page note, as in rule 1. (Part 3) The name must also
   fail through Cloudflare: the DNS check asks one resolver from one place,
   whose own trouble is no outage. The origin check needs the
   checker's probe addresses allowed through the load balancer's
   Cloudflare-only rule, or a header the rule accepts (part 2).
5. Security: root sign-in, a new IAM user or access key, a policy change by
   any principal other than the CI apply role and Identity Center's own
   provisioning (their changes are expected, and are morning items), a
   change to CloudTrail, the log bucket or a backup vault, a high severity
   GuardDuty finding. As built in part 2 (`modules/alerts`): also any
   change to the alerting itself (an EventBridge rule, an alert topic,
   GuardDuty's detector or filters, the flow logs) by anyone but an
   operator, and any change to `OrganizationAccountAccessRole` by anyone.

**Look in the morning** (email and the Grafana list, never a push): a pod
restarted or evicted, a node replaced, an RDS or Valkey failover that
completed, Redis restarted empty, the autoscaler at its maximum, the latency
SLO or a slow availability burn (6 times over 6 hours), Cloudflare hit rate
under target, storage over 80%, a certificate expiring within 21 days (and
again at 7), a failed backup copy job to Frankfurt (the next day's retries
it; point in time recovery covers the gap), S3 replication failures, a failed
monthly restore drill, a medium GuardDuty finding, an image or dependency
advisory. (Part 3) Also a failed failover drill (decision 20): it has undone
what it did, and the site was watched while it ran. Everything here
heals itself or can wait. The failed drills reach the morning SNS topic of
`modules/alerts` directly, so they need no Grafana. The restore drill deletes
an RDS instance a month, which would otherwise page: its role deleting an
instance named `drill-*` alerts nobody (the trail keeps the call). Anything
else that role changes or tries to, another instance's deletion included,
pages, and the failover drill's role is exempt from nothing.

(Part 3) A drill, or the job that ends old break-glass tokens, that has not
finished when it was due is a morning item too, and so is a collector or an
outside check that went silent: a watch that stopped must say so.

**Where.** Grafana Cloud's free tier (10,000 metric series, alerting, 3 IRM
users, 100,000 synthetic checks a month; $19 a month Pro if outgrown,
https://grafana.com/pricing/) holds the rules and runs the external checks,
**outside AWS**, so an AWS outage still pages. To stay inside the free tier the
external checks run every 2 minutes from two locations: `/health/ready` through
Cloudflare and at the origin is 4 × 21,900 = 87,600 runs a month, and the TLS
and DNS check every 5 minutes from one location adds 8,760, 96,360 in all (a
10 minute rule still sees several failures in a row). (Part 3) Alloy sends
only the series a rule reads: requests that write or are the admin's, and two
buckets of their durations (1.024 s and all), which keeps the site well under
10,000 series; the pod label stays, since dropping it would merge two servers'
counters into one that jumps. If either limit is passed, Pro is the Grafana
line in the cost table's growth column. Grafana Alloy in the cluster
scrapes `/metrics` with `METRICS_TOKEN`. (Part 3) What AWS itself knows (RDS,
ElastiCache, AWS Backup, S3 replication) is a CloudWatch alarm or EventBridge
rule in the account (`modules/observability`), to the same SNS topics as the
security events, not a forward to Grafana: no outside account needs a role
here, and the storage and backup alerts work with Grafana down. Pushover
receives those by its email gateway. Rules are code
(`deploy/aws/observability/rules.yaml`, in Prometheus' own format, so that
promtool tests them against made up outages and quiet nights in CI). What each
alert means and what to do: [on-call.md](../deployment/on-call.md).
**Phone push: Pushover**, $4.99 one time
per platform per admin (https://pushover.net/pricing), with emergency priority
(repeats every 60 seconds until acknowledged, overrides quiet hours). Chosen
over PagerDuty's free tier (100 SMS a month, more to set up for two people)
and ntfy (best effort, a single server). Its servers are in the US, outside
AWS's EU regions and Cloudflare.

### 12. Status page: Upptime on GitHub Pages

**Upptime** (https://github.com/upptime/upptime): a separate public repository
whose GitHub Actions check trovato.site, a sample site, the admin sign-in page
and `/health/ready` every 5 minutes, records incidents as GitHub issues, and
publishes a static status page on GitHub Pages. **$0.** It runs on GitHub's
infrastructure (Azure and GitHub's Pages CDN), so it stays up when AWS or
Cloudflare's proxy is down. It is published at `status.trovato.site` through a
**DNS-only** (not proxied) Cloudflare record. GitHub redirects the Pages address
`https://trovato-status.github.io/` to that name, so the on call guide gives the
repository, `https://github.com/trovato-status/trovato-status.github.io`, whose first
page has the same table, for the day Cloudflare's DNS itself is the problem. Chosen
over Better Stack (its status pages run on AWS) and Instatus or UptimeRobot
(hosting not stated) because it is free, lives in git, and its hosting is known
to be outside both.

### 13. Infrastructure as code: OpenTofu under `deploy/aws/`

- **OpenTofu** (MPL-2.0, a CNCF project, https://www.cncf.io/projects/opentofu/),
  not Terraform (BUSL since 1.6). OpenTofu's state encryption (1.7+,
  https://opentofu.org/docs/v1.7/language/state/encryption/) encrypts state and
  plans with an AWS KMS key, so even a leaked state file holds nothing
  readable. Remote state in an S3 bucket (versioned, KMS, Block Public Access)
  with S3 native locking (`use_lockfile = true`), no DynamoDB table.
- **Layout** (as built in part 2): `deploy/aws/bootstrap/` (the state bucket
  and KMS key, applied once in the management account with local state, then
  migrated into the bucket); `deploy/aws/modules/` with `network`, `eks`,
  `database`, `cache`, `shared` (KMS keys, the shared secrets, EFS, the load
  balancer's security group, the External Secrets and database
  administration roles, the pull-through cache), `site` (one per site:
  bucket and Frankfurt replica, secrets, web role, image repository, EFS
  access point, certificate), `backup`, `alerts`, `mail`, `github-oidc`,
  `log-archive`, and `install`, which composes them for one region install
  and holds the two profiles; and the environments `deploy/aws/envs/management`
  (the organization, its accounts and policies, Identity Center, the budget),
  `envs/log-archive`, `envs/eu-south-1-prod` and `envs/scratch`, a throwaway
  copy whose `tofu destroy` is in the README. Kubernetes: `deploy/aws/kubernetes/`
  `platform/` (node class and pool, load balancer class, network policy, the
  External Secrets values), `site/` (templates rendered per site into
  `deploy/aws/sites/<site>/`, which is committed) and `dba/` (the database
  step). Scripts: `deploy/aws/scripts/`. One `tofu apply` per environment
  from a clean account, in the order the README gives.
- **Checks in CI** (part 2, the Infrastructure job,
  `scripts/ci-infra-check.sh`): `tofu fmt -check -recursive`, `tofu
  validate` in every root (with `-backend=false`), `tflint` 0.66 with the AWS
  ruleset 0.50, `trivy config` 0.76.2 failing on any finding of any severity
  not accepted, the site templates rendered and checked by kubeconform
  (strict, core kinds; the CRDs are counted and skipped), shellcheck on every script, no static
  AWS key in any workflow (`scripts/ci-check-no-static-aws-keys.sh`) and
  every `FROM` pinned by digest (`scripts/ci-check-pinned-images.sh`); the
  two checks have fixture tests in `scripts/ci-scripts-test.sh`. Tools are
  pinned by version and checksum (tofu) or image digest (tflint, trivy).
  Accepted findings, each with its reason beside the code
  (`#trivy:ignore`) or in `deploy/aws/.trivyignore.yaml`:

  | Finding | Severity | Where | Why accepted |
  |---|---|---|---|
  | AVD-AWS-0040, EKS public endpoint | Critical | `modules/eks` | Deploy, rollback and break glass must work from a laptop with cluster credentials alone (decision 8); a private endpoint needs a VPN or bastion in front, one more thing that must be up during an outage. The endpoint is limited to the admins' networks (`admin_cidrs`, a validation refuses `0.0.0.0/0`, so AVD-AWS-0041 passes), and every request still needs an IAM or service account identity. **This is the one high or critical finding accepted; Jeremy accepted it on 2026-11-29** (README, Making the API private). |
  | AVD-AWS-0177, RDS deletion protection | Medium | `modules/database` | On everywhere but scratch, whose `tofu destroy` must run. |
  | AVD-AWS-0089, bucket access logs | Low | `bootstrap`, `modules/log-archive` | Every access is by an operator's session or a service, recorded by the organization trail; access logs of the log bucket would be logs of logs. |
  | AVD-AWS-0163, CloudTrail bucket logging | Low | `modules/log-archive` | As above. |
  | AVD-AWS-0162, CloudTrail to CloudWatch Logs | Low | `modules/log-archive` | Alerts read the trail through EventBridge (decision 11), which needs no log group; a log group would double the cost of every event. |
  | AVD-AWS-0143, policy on an IAM user | Low | `modules/mail` | The SES SMTP user (decision 6) must be a user; its one inline policy is the narrowest there is. |
  | KSV-0013, image tag | Medium | `kubernetes/site` | The image is a placeholder the scripts fill only with `repository@sha256:digest`. |
  | KSV-0011, CPU limit | Low | `kubernetes/site` | A CPU limit throttles a pod that could use an idle core; memory is limited. |
  | KSV-01010, secret in a ConfigMap | Medium | `kubernetes/site/30-config.yaml` | Matched on the names `SMTP_PORT` and `SMTP_FROM_EMAIL`: a port and a public address. |

### 14. Sleep profile: one variable between two sizes (part 2, ruling 2)

`profile = "launch"` or `"sleep"` (`deploy/aws/modules/install/profiles.tf`)
moves the platform between two sizes with no data lost and nothing rebuilt:
every resource keeps its identity, and only sizes and counts change.
`deploy/aws/scripts/set-profile.sh sleep|launch` writes the variable to
`envs/<env>/profile.auto.tfvars`, applies, and sets each site's replica
range; the README's "Sleeping and waking the platform" has the commands.

| | Launch | Sleep |
|---|---|---|
| RDS | `db.t4g.medium`, Multi-AZ | `db.t4g.small`, single-AZ |
| Valkey | 2 × `cache.t4g.small`, automatic failover | 1 × `cache.t4g.micro` |
| Web servers per site | 3 to 4 | 1 to 2 |
| Nodes | as the pods need (3 `t4g.medium` at launch) | as the pods need (1 `t4g.medium`) |
| GuardDuty | detector, plus S3, EKS audit, RDS login and runtime protection | detector only (CloudTrail, VPC flow logs, DNS) |
| GitHub Enterprise audit log streaming | on | off (a GitHub billing step, README) |
| Backups, the trail, Object Lock, Vault Lock, TLS, alerts, the status page | on | **on, unchanged** |

**One failover per switch, never a reboot.** Changing the class of a single
instance reboots it (several minutes without a database). So each switch has
a middle step, `db_transition`: the sleep class with Multi-AZ on.

- To sleep: first the class is changed while Multi-AZ, which RDS does by
  modifying the standby first and then failing over, 60 to 120 seconds.
  AWS lists a modification among the causes of a failover and gives that
  time (https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/Concepts.MultiAZ.Failover.html);
  no AWS page states the standby-first order, so it is to be proved in
  scratch before production's first switch (README).
  Then the standby is removed, which does not touch the primary
  (https://repost.aws/knowledge-center/rds-convert-single-az-multi-az).
- To wake: first a standby is added, which has no downtime
  (https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/Concepts.MultiAZ.Migrating.html).
  Then the class is changed with one failover, 60 to 120 seconds.

Valkey changes online: vertical scaling, up or down, keeps the cluster
available (https://docs.aws.amazon.com/AmazonElastiCache/latest/dg/redis-cluster-vertical-scaling.html).
Removing or adding the replica is done "with no cluster down time"
(https://docs.aws.amazon.com/AmazonElastiCache/latest/APIReference/API_DecreaseReplicaCount.html).
Its contents are kept.

**Expected downtime of each switch:** writes and uncached reads fail for one
RDS failover, 60 to 120 seconds; readers served from Cloudflare's cache see
nothing. Trovato's own part, measured locally (part 2): with Postgres stopped
for 60 seconds under a probe of `/health/ready` every 0.2 seconds, readiness
failed 0.64 seconds after the stop and was back 0.27 seconds after Postgres
accepted connections again. So the site's outage is the failover plus under
a second. The whole switch takes longer than the outage (each RDS step is
tens of minutes of modification); the script prints the time of each step.

**What is lost while asleep:**

- Automatic database failover: an instance failure is a restart or a
  replacement of the single instance, minutes to tens of minutes without
  writes, and it pages (decision 11, rule 2). (Part 3) A failure RDS cannot
  heal in place, such as a lost zone or volume, needs a point in time restore by
  hand, which AWS says can take several hours
  (https://aws.amazon.com/rds/features/multi-az/). The failover drills do
  nothing while asleep: there is nothing to fail over to.
- The Valkey replica: a node failure empties Redis, so everyone signed in is
  signed out (decision 4).
- Spare servers: with one pod per site, a node replacement or a deploy's pod
  swap is a few seconds to a minute without writes (the PodDisruptionBudget
  lets the one pod move; decision 2).
- The GuardDuty protections named above, and GitHub git event streaming (git
  events then live 7 days at GitHub only).
- Headroom: `db.t4g.small` has 2 GiB and about 200 connections
  (`max_connections` from memory), enough for a few sites at one or two pods
  each.

Nothing that protects data is in the profile: backup plans, retention, the
Frankfurt copies, the trail, the log archive's Object Lock and the alerts are
the same in both.

### 15. Sites: one platform, a namespace per site (part 2, ruling 3)

The first tenant is the project website, trovato.rs
(`jeremyandrews/trovato-site`). The hosting network is a later site on the same
platform. One region install (`modules/install`) holds the shared platform:
the VPC, cluster, RDS instance, Valkey group, EFS, the load balancer's
security group, KMS keys, backups and alerts. Each site in the `sites` map
(`envs/<env>/terraform.tfvars`) gets its own:

| Per site | What |
|---|---|
| Namespace | `<site>`, Pod Security `restricted`, a network policy that lets only the load balancer's public subnets reach the pods, on their port only, so no other site's pod can call them (pods run in the private subnets); `TRUSTED_PROXIES` is those subnets and Cloudflare, never the whole VPC |
| Database | `<site_with_underscores>` with its own owner and app roles (decision 3) |
| Redis | its own logical database, `redis_db` (decision 4) |
| Host names and certificate | its own ACM certificate for its host names (DNS validated in Cloudflare), and its own rules on the shared load balancer (one ALB group, so one ALB bill) |
| Files | its own bucket and Frankfurt replica, its own web role through Pod Identity (namespace `<site>`, service account `trovato`) |
| Image | its own ECR repository `trovato/<site>`, pushed only by its own GitHub repository's role (`modules/github-oidc`: `main`, `v*` tags and the `production` environment, one hour) |
| Secrets | `trovato/<site>/*` (decision 6) |
| Mail | its own verified domain (`mail_domain`) in Postmark, through the install's one token (part 3; an SES identity as well with `ses_enabled`) |

A site is added in two commands after a line in `terraform.tfvars`: `tofu
apply`, then `deploy/aws/scripts/add-site.sh <site> <image@digest>`. That
makes its secrets, its database and roles, renders its manifests into
`deploy/aws/sites/<site>/` (committed) and deploys it (README, Adding a site).
A site is a boundary between sites' data and permissions; it is not a
boundary against the platform's admins, who run every site.

### 16. Accounts: a personal management account (part 2, ruling 4)

The management account is Jeremy's own AWS account. It turns on AWS
Organizations and holds only the organization, its service control policy,
Identity Center, the budget and the organization trail
(`deploy/aws/envs/management`). `trovato-log-archive` (Security OU) and
`trovato-prod-eu` (Workloads OU, with an optional `trovato-scratch`) are
member accounts the management environment creates. Members' bills are paid
by the management account (consolidated billing).

- Milan is an opt-in region: the management account turns it on in the
  console (README, step 1), and `aws_account_region` turns it on in each
  member.
- Scratch is in its own `Sandbox` OU, whose only policy keeps it in the
  organization. The Workloads OU's guardrails would refuse its `tofu
  destroy` (GuardDuty, protected keys).
- The guardrails also protect the keys of the copies. The KMS keys of the
  audit logs, the backup vaults and the file replicas are tagged
  `TrovatoProtected`. No principal in a member account may delete, disable,
  re-tag or re-policy them, admins included. Only a session arriving from
  the management account (`OrganizationAccountAccessRole`) may. Object Lock
  (the logs) and Vault Lock (the backups) keep the objects, but a deleted
  key would make them unreadable. The file replicas have no such lock: an
  admin-level breach of production could rewrite the replica bucket's
  policy and delete its versions (it pages). What a breach cannot delete is
  the database's copies in the Frankfurt vault; files are kept against
  mistakes (versioning, the replica), not against a stolen admin session.
  Object Lock on the replica bucket would close that, at the price of
  never deleting a file before its retention ends. Jeremy ruled on 2026-11-29: no Object Lock on the file replicas for now, to be decided again before the hosting network takes real users. That role is itself kept as it is (`KeepTheAccessRole`):
  nobody in a member account may change whom it trusts, its policies or its
  tags, or delete it, or an admin of production could make it trust
  production and borrow the exemption; any change to it pages, whoever
  makes it. The alert rules and topics are kept the same way
  (`KeepTheAlarms`): only the admins' role and the access role may change or
  remove them or their subscriptions, or set a data protection policy on a
  topic (one that denies every message would stop all publishing, round 6). So are the topics' KMS keys (tagged
  `TrovatoAlerts`, `KeepTheAlarmKeys`: a disabled key would silence both
  topics and could not page about itself), GuardDuty's detector, filters and
  trusted lists (a trusted list suppresses every finding about what it
  names) and the VPC flow logs (`KeepTheWatchers`). No one may make a role
  named like the admins' Identity Center role (`NoLookalikeAdminRoles`):
  the alerts tell an operator by a session ARN, which has the role's name
  and not its path. Deleting a log group, turning off a bucket's Object
  Lock default or the account's public access block, and deleting the
  database or a snapshot are watched too. Every change to a rule, a
  topic, a topic key, GuardDuty or the flow logs is watched in every region
  (decision 11). Site names that are the platform's own (`trovato-dba`,
  `shared`, `kube-*` and the like) are refused by tofu and the scripts.
- The state bucket lives in the management account. Each member account's
  admins may use only their own environment's objects in it (`bootstrap`,
  `member_state`), so a scratch session cannot touch production's state.

**Moving billing to a company needs no rebuild.** Two ways, in order of
preference:

1. Change the management account's contact, payment method, tax registration
   and legal name to the company's in the Billing console. The account, the
   organization, every member account and every resource stay as they are,
   and nothing in `deploy/aws/` changes.
2. If the company must own the management account itself: a member account
   can leave and join another organization
   (https://docs.aws.amazon.com/organizations/latest/userguide/orgs_manage_accounts_remove.html).
   This is a move of accounts, not a rebuild. It does need care: the
   `StayInTheOrganization` policy must be detached first; the organization
   trail, centralized root access and Identity Center belong to the old
   organization and are recreated in the new one by applying
   `envs/management` there; and the log archive's Object Locked objects stay
   in the log archive account, which moves with them.

The README's "Moving billing to a company" has the steps for both.

### 17. Round 2's open items (part 2, ruling 5)

- A missing Pod Identity stops the start: decision 5.
- S3 error bodies never reach a log, and no session token ever does:
  decision 5.
- The dead `ImageStyleService` disk helpers are deleted (`cache_path`,
  `validate_cache_path`, `has_cached`, `save_derivative`,
  `process_responsive`, `list_styles`, `normalize_path` and the
  `cache_dir` field). Derivatives go only through the file store (decision 5).
- The SES SMTP key is documented, rotated and paged on rather than replaced:
  decision 6.

### 18. TLS to Postgres and Redis, and the crates it adds (part 2)

(B532 moved the provider from `ring` to `aws-lc-rs`; see section 19.)

RDS takes TLS only (`rds.force_ssl`), and ElastiCache's transit encryption is
`required`. Trovato had no TLS for either (see "What `main` does today").
Part 2 turns on features of crates already in the workspace, with no new
direct dependency:

| Crate | Feature | Why this one |
|---|---|---|
| `sqlx` 0.9 | `tls-rustls-aws-lc-rs` | rustls on `aws-lc-rs` with the webpki roots (section 19; sqlx builds its own provider with rustls' default group order, so Postgres offers the hybrid first but P-256 before P-384); not native TLS (OpenSSL at run time). `sslmode=verify-full` with `sslrootcert` checks the RDS certificate against the region's bundle. |
| `redis` 0.27 | `tokio-rustls-comp` | `rediss://` for the cache, rate limits and locks. |
| `fred` 10 | `enable-rustls` | `rediss://` for sessions (`tower-sessions`), on `aws-lc-rs`. |

New crates in the lock file, all transitive: `rustls-native-certs` (the
system's roots, which sign ElastiCache's certificates; the image has
`ca-certificates`), `rustls-pemfile`, `openssl-probe` (where the roots are),
and `security-framework` (macOS only, for development). `cargo audit` reports
`rustls-pemfile` as unmaintained (RUSTSEC-2025-0134), a warning with no
vulnerability. It is pulled in by `redis`, and goes when `redis` moves to
`rustls-pki-types`' own PEM parser. A dev-dependency, `tokio-rustls` (already
in the tree), lets the tests stand up a TLS server.

`crates/kernel/tests/tls_connections_test.rs` proves each path against a
local TLS server with a test certificate authority
(`crates/kernel/tests/fixtures/tls/`):

- Postgres completes a verified handshake, and refuses a server its root does
  not name;
- the `redis` client speaks TLS to a `rediss://` URL;
- sessions do too.

Each test fails on `main`'s features with the errors quoted above. Single
server and self hosted installs are unchanged: a `postgres://` URL without
`sslmode` and a `redis://` URL connect as before.

### 19. Key exchange groups (B532)

Every TLS connection the `trovato` binary opens (Postgres, Redis, SMTP, S3,
outbound HTTP for plugins and AI providers, external login, OTLP) is rustls on
`aws-lc-rs`, because `ring` has no ML-KEM. `trovato::tls::install_crypto_provider`
runs first in `main` and sets the order the clients offer, from most to least
preferred:

1. `X25519MLKEM768`, the post quantum hybrid;
2. `secp384r1`;
3. `x25519`;
4. `secp256r1`.

No group is removed, so a managed endpoint that offers only classical groups
still connects. A server that supports the hybrid negotiates it; one that does
not gets P-384 if it has it, and otherwise X25519 or P-256.

HTTPS for visitors is not Trovato's: the load balancer or ingress in front of
it terminates it, and its policy (groups, protocol versions, certificates) is
set there. Trovato's own connections are the outbound ones above.

To check what a managed database negotiated, connect through a proxy that logs
it or read it from the server's side. From a workstation with OpenSSL 3.5 or
later, `openssl s_client -starttls postgres -connect HOST:5432 -groups X25519MLKEM768`
prints `Negotiated TLS1.3 group:` for what that endpoint accepts; for Redis use
`openssl s_client -connect HOST:6379 -groups X25519MLKEM768`. The kernel's own
check is `tls_connections_test`, which reads the group from the server side of a
stand in for each client path.

`sqlx` is the one exception to the order: it builds its own `aws-lc-rs` provider
with rustls' default order (hybrid, X25519, P-256, P-384), so Postgres offers
the hybrid first but prefers P-256 to P-384 until `sqlx` takes the process
default.

Outbound HTTP (plugins, AI providers, external login) verifies against the bundled
webpki roots, not the host trust store, so a private CA installed on a node does
not authenticate an endpoint; plugin HTTP trusted the node's system roots before
B532 and now trusts the same roots as external login.

`ring` stays compiled in because `redis` 0.27 and `jsonwebtoken` 9 enable it in
their own manifests; it is never the process default, and the provider chosen
above is what `redis` connects with.

### 20. Failing over on purpose (part 3)

Production fails over every month, on purpose, under load. A failover path
that is only used in an emergency is assumed broken.

`deploy/aws/scripts/failover-drill.sh` breaks one part, waits until the
platform is whole again and compares the outage with a budget. The load runs
throughout: a page view, an admin page (`/admin/people`) and a write (an API
token made and revoked), straight to the load balancer, past Cloudflare's
cache. The outage is the time from the first failed request of any kind to the
end of the last one. It is measured the same way for every part.

| Drill | What it does | Budget | Why that much |
|---|---|---|---|
| `database` | `aws rds reboot-db-instance --force-failover` | 150 s | RDS says 60 to 120 seconds for a failover (https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/Concepts.MultiAZ.Failover.html); Trovato serves again within a second of the database answering (measured), and the rest is margin for the name to move |
| `cache` | `aws elasticache test-failover` | 60 s | Promotion takes a few seconds once the loss is seen; a server's old connections are replaced on their first refused write |
| `zone-planned` | with the most servers the site may have, a zonal shift away from one zone, then cordon and drain its nodes until no server stands there | 0 failed requests, and 95% of admin pages and writes within 1 second | Nothing is lost without warning, so nothing may fail; the second is the latency SLO (decision 11) |
| `zone-unplanned` | one zone's subnets lose their network (AWS FIS), 6 minutes, no warning | 90 s | The load balancer drops a target after two failed checks 5 seconds apart, and a Valkey primary in that zone is replaced within a minute or so |
| `pod` | a server is deleted with no grace | 15 s | The same two health checks, plus the requests it held |
| `node` | every server on a node is deleted with no grace, and the machine with them, until it is gone and they stand elsewhere | 60 s | As a pod, with up to two servers gone at once |

A drill never starts on a site that is not whole or while requests already
fail, undoes what it did however it ends, and stores its one line result in the
ConfigMap `failover-drill-results`. A failed drill is a morning item, never a
page. Asleep it changes nothing and says so.

- **What users lose when Valkey fails over.** Writes stop for "usually just a
  few seconds", and since replication is asynchronous a small amount of data
  may be gone
  (https://docs.aws.amazon.com/AmazonElastiCache/latest/dg/AutoFailover.html):
  a session made in that moment (that person signs in again), a few counts
  (a limit is a little looser for a minute), a lock a cron task held (it can
  run again, and is idempotent). Every server sees the new primary and clears
  its caches (decision 4). Requests that need a session fail until the
  promotion; that is what the budget counts.
- **Two zones carry the launch load.** Launch runs three servers, one a zone,
  and four at most. Each asks for 350m of CPU, so two fit a `t4g.medium` beside
  the platform's own pods, and the two nodes left after losing a zone hold all
  four. Both zone drills raise the site to those four before they break
  anything, and put the minimum back after. The planned one also fails when
  fewer than 4 requests a second were served throughout: that is launch
  traffic at ten times its average (the cost table's egress, about 50 GB a
  month, is a million answers of 50 KB, 0.4 a second). The old maximum of six did not fit two zones. The three nodes are the
  same, so this costs nothing; the price is that a site that outgrows four
  servers needs larger nodes first (the growth column). A lost zone's servers
  move after 60 seconds, not Kubernetes' default 5 minutes.
- **The unplanned zone is a network cut, not stopped machines.** EKS Auto Mode
  does not let anyone stop its instances, and what a zone outage looks like
  from outside is a zone that no longer answers. FIS cuts the subnets of one
  zone by itself and puts them back by itself after 6 minutes, even if the
  drill dies. The machines come back with the network, so this drill shows
  that a zone's servers are replaced, and the `node` drill that a machine is.
  The drill takes a zone without the database's primary (that has
  its own drill), and without Valkey's when it can.
- **A deploy uses the same path.** A rollout replaces one server at a time:
  the new one must pass its own readiness check and the load balancer's
  (`eks.amazonaws.com` pod readiness gate) before the old one drains, and the
  old ones leave zone by zone (`deploy.sh` sets their deletion cost). That is
  the path `zone-planned` proves, so every deploy practises it
  ([upgrades](../deployment/upgrades.md)).
- **Connections do not outlive a failover.** Postgres connections live at most
  30 minutes and 10 idle; Redis connections, the session pool's included, now
  the same. A Redis connection that finds itself on a replica (a write refused
  with `READONLY`) is replaced at once, which the lifetime alone would leave
  for half an hour. `cluster_test` kills Postgres and Redis for five seconds
  each under two serving nodes, and asserts that both serve again with no
  restart; `redis_reuse_test` proves the lifetime, and the demoted primary
  against a stand-in that answers `READONLY`.
- **Schedule.** The restore drill on the first Wednesday of the month and the
  failover drills on the first Thursday, both at 10:00 in Italy, as CronJobs
  in the namespace `trovato-drill` (`deploy/aws/scripts/setup-drills.sh`).
- **Still true for one process.** Two servers agree on users, roles, items and
  content types at once (`cluster_test`). The set of enabled plugins does not
  follow: a server reads it when it starts, so enabling one asks for a restart
  of the servers.

## Monthly cost

USD, on-demand, 730 hours a month, Milan prices from the AWS price list
(offer files of 2026-11-01). Rounded; "est." marks a figure from a size not
in the price list (doubled from the next size down) or a usage guess.

| Item | Launch (a few hundred sites) | Sleep (part 2, decision 14) | Growth (ten thousand sites) | Each extra region (launch size) |
|---|---|---|---|---|
| EKS control plane | 73 | 73 | 73 | 73 |
| Nodes (Auto Mode fee included) | 3 × `t4g.medium`: 94 | 1 × `t4g.medium`: 31 | 4 × `m8g.large`: 343 | 94 |
| RDS PostgreSQL | Multi-AZ `db.t4g.medium` 106 ($0.145/h), 50 GB gp3 13 ($0.266/GB): 119 | Single-AZ `db.t4g.small` 26 ($0.036/h), 50 GB gp3 7 ($0.133/GB): 33 | `db.m8g.xlarge` 575 (est.), 500 GB 133: 708 | 119 |
| Connection pooler | none | none | none (about 100 pods before one is needed) | none |
| Valkey | 2 × `cache.t4g.small` ($0.0288/h): 42 | 1 × `cache.t4g.micro` ($0.0144/h): 11 | 2 × `cache.t4g.medium`: 84 (est.) | 42 |
| NAT gateway (one) and data | 39 | 39 | 62 | 39 |
| Application load balancer | 28 | 28 | 80 | 28 |
| Public IPv4 addresses (the NAT gateway and the load balancer in each of 3 zones, $0.005 an hour each) and node volumes (40 GiB gp3 each, est. $3.7) | 15 + 11 = 26 | 15 + 4 = 19 | 15 + 15 = 30 | 26 |
| EFS (Pagefind index) | 1 | 1 | 10 (est.) | 1 |
| S3 files + Frankfurt replica + requests | 5 | 5 | 120 | 5 |
| AWS Backup snapshots + Frankfurt copies | 10 | 10 | 105 | 10 |
| Secrets Manager (5 per site, 2 shared, the RDS master: $0.40 each) and KMS (19 keys at $1: production 12, of them 3 for its alert topics; management 4; log archive 3) | 22 | 22 | 24 | 15 |
| CloudTrail data events, GuardDuty, CloudWatch | 17 (est.) | 9 (est.: GuardDuty detector only) | 80 (est.) | 15 (est.) |
| Log archive bucket (Object Lock) | 1 | 1 | 5 | shared |
| ECR (part 3: with Trovato's own releases and ten builder images) | 3 (est.) | 3 (est.) | 3 (est.) | 3 (est.) |
| Internet egress to Cloudflare | 5 (est.) | 3 (est.) | 92 (est.) | 5 (est.) |
| Grafana Cloud | 0 (free tier) | 0 | 50 (Pro, est.) | shared |
| GitHub Enterprise Cloud (2 users) | 42 | 0 (streaming off, plan cancelled) | 42 | shared |
| Pushover | about 10 once (2 admins) | | | shared |
| Watching (part 3): 8 CloudWatch alarms at $0.10, a secret, and the write probe's file requests (one put, get, list and delete a minute for each server) | 4 (est.) | 3 (est.) | 6 (est.) | 4 (est.) |
| Upptime status page | 0 | 0 | 0 | shared |
| Mail: Postmark, Basic, 10,000 mails (part 3, decision 6) | 15 | 15 | 87 (est.: 50,000 mails) | shared |
| The drills (part 3, decision 20): one FIS action in one zone, 6 minutes at $0.10 a minute, 0.60; the restored instance, about an hour, under 0.20; a secret, 0.40 | 1 | 1 | 2 (est.) | 1 |
| Nodes for losing a zone (part 3, decision 20): four servers at most, which the same three nodes hold | 0 | none kept | 0 (est.: 4 nodes, at least one a zone) | 0 |
| **Total a month** | **about 545** | **about 305** | **about 2,000** | **about 480** |

Sleep prices are from the same Milan offer files (RDS `db.t4g.small`
single-AZ PostgreSQL $0.036 an hour, gp3 single-AZ $0.133 per GB-month,
ElastiCache Valkey `cache.t4g.micro` $0.0144 an hour). Asleep, the fixed
costs dominate: the control plane, the NAT gateway and the load balancer are
$140 of the $305, and the same in both profiles. The $305 assumes the GitHub
Enterprise plan is cancelled while asleep; kept, it is about $345. The
CloudTrail, GuardDuty and CloudWatch line is the least certain: the EKS
audit log and the database's connection log grow with traffic, and
Runtime Monitoring is billed per vCPU; measure it in the first month. Halving them would mean
another design (no NAT gateway, a cheaper front door), not a profile.

Cloudflare (BG9, BG17) is outside this table. At the growth size the database
is two fifths of the bill; Aurora I/O-Optimized or reserved instances (about 30
to 40% off for a one year commitment) are the levers, and the 37signals
argument is worth rechecking then.

## Security review of this design

- No security check in Trovato is weakened. The access check on every file is
  kept by design; nothing hands out a URL into the store; the bucket is never
  public.
- The only new trust is the S3 client crate, a maintained Apache project, and
  the credential sources it reads, which are AWS's standard chain.
- A breach of the production account cannot delete its audit trail (Object
  Lock in another account) or its backups (Vault Lock in compliance mode).
  A new IAM user, role or access key made by anyone but an operator pages
  (a new KMS key does not: it can only encrypt what its maker writes). A stolen
  operator session (an admin's Identity Center role) is the limit: its
  changes are morning items, and it may change the alarms; the guardrails
  above still hold for it. A breach of the repository or CI cannot reach AWS
  beyond a one-hour role limited to deploying images.
- (Part 2) New trust: the External Secrets Operator (chart 2.15.0, pinned)
  and its controller role, which can only assume the per-site
  `trovato-secrets-*` roles (decision 6); and rustls with `aws-lc-rs` for the
  database and Redis connections (decision 18). The database URL verifies
  the server's certificate and host name; nothing connects in plain text.
- (Part 2) What a compromised site's pod can reach: its own bucket prefix,
  its own database (as its owner, decision 3: it can change its own schema,
  never another site's), its own Redis database (others' too, with the
  shared token: decision 4), mail (the Postmark token is shared, so it can send
  as any site's verified domain), and the internet through the NAT. It cannot
  reach another site's pods (network policy), secrets or bucket (IAM and the
  bucket policy's principal list). Nor the shared EFS file system: an
  access point gives each site its own directory, but a pod speaking NFS
  itself would not be held to it and could rewrite another site's Pagefind
  index. The node mounts the volume, so the pods never need the NFS port,
  and the site's egress policy allows only DNS, Postgres, Valkey, HTTPS
  and the Pod Identity agent (and SMTP for a site that mails over SES).
- (Part 2) The load balancer takes HTTPS from all of Cloudflare's address
  space, so another Cloudflare customer can point a zone at the origin and
  reach it without this site's Cloudflare rules (WAF, rate limits).
  `TRUSTED_PROXIES` still names the real client, so this bypasses
  Cloudflare's rules, not Trovato's. Authenticated origin pulls (the ALB's
  mutual TLS against Cloudflare's origin pull authority) would close it; not
  built, since the outside checker and the drills' load, which ask the origin
  directly, would each need a certificate of their own.
- (Part 2) The audit trail and the backup copies cannot be made unreadable
  from production: their KMS keys are tagged `TrovatoProtected`, and the
  guardrail policy refuses deleting, disabling, re-tagging or re-policying
  them from inside a member account, and changing the access role that is
  the one exemption (decision 16). Each account watched
  pages on its own changes (decision 11, rule 5): the management account
  in us-east-1, Milan and the trail's region, the log archive and
  production in their regions and us-east-1.
- (Part 2) Accepted limits, each named by review round 2:
  - The shared EFS file system has no file system policy, and every access
    point uses user 10001. A pod outside the site namespaces (External
    Secrets, metrics-server, the dba Job) has no egress policy and could
    mount the file system root over NFS and rewrite any site's Pagefind
    index. The site pods cannot (their egress policy). A file system policy
    requiring an access point with IAM mount authorization does not
    separate sites either, because the CSI node driver mounts with its own
    role for all of them; per-site file systems would, at $0.30 a month
    each plus mount targets. The index is rebuilt from the database, so the
    loss is a wrong search result until the next rebuild.
  - Secrets isolation between sites: the External Secrets controller may
    assume every `trovato-secrets-*` role, the dba one included. Only the
    admins can create SecretStores, and (part 3) the API server refuses one
    that names any role but its own namespace's, or that would act for every
    namespace (`kubernetes/platform/secretstore-policy.yaml`, a
    `ValidatingAdmissionPolicy`: no webhook that could be down).
  - `create-site.sql` sends the two roles' passwords as plain `PASSWORD`
    literals. If that statement failed, or took over a second (waiting on a
    lock: `log_min_duration_statement = 1000`), Postgres would log it, and the
    `postgresql` log goes to CloudWatch in the same account. Computing a
    SCRAM verifier in the Job needs a client-side tool the Postgres image
    lacks; the statements fail only on a broken database, and the
    passwords are rotated by re-running add-site with `_b`.
  - The GitHub OIDC trust names the repository by name, with `main`,
    `v*` tags and the `production` environment. It is as strong as that environment's
    protection rules and the tag ruleset (README, Adding a site, which sets
    both); a repository deleted and recreated under the same name would
    match. Pushing an image never deploys it (`deploy.sh` takes a digest
    an operator names).
  - Every SNS email carries an unsubscribe link that needs no sign-in, and
    an unsubscribe made that way names no principal, so the watch on
    `Unsubscribe` may not see it. Pushover forwards the email to phones.
    Confirming each subscription with `AuthenticateOnUnsubscribe=true`
    (https://docs.aws.amazon.com/sns/latest/api/API_ConfirmSubscription.html)
    closes it; that needs the confirmation token from the email, so it is
    a step of the on call guide (part 3).
  - (Part 3) Any change in Identity Center's directory (its source, a person,
    a password, an MFA device; `sso-directory.amazonaws.com`) pages, by
    anyone, and an added EKS identity provider
    (`AssociateIdentityProviderConfig`) is watched like any other way into the
    cluster. AWS publishes no list of the directory's event names, so the rule
    takes them by verb (`Create`, `Update`, `Delete`, ...): one that starts
    with another verb is not seen.
  - The External Secrets chart is pinned by version, not by digest, and the
    RDS master password stays in the `trovato-dba` namespace's Secret
    between site additions (refreshed hourly). Only the admins reach that
    namespace.
  - The Cloudflare IPv6 rules on the load balancer apply to nothing while
    the VPC and load balancer are IPv4 only; they are kept so that turning
    on dual stack needs no security group change. All five EKS control
    plane log types stay on (trivy AVD-AWS-0038 asks for all five).
- (Part 3) What the drills add. Two roles that only the pods of the namespace
  `trovato-drill` can take. The restore role makes and deletes `drill-*`
  databases, reads the site's file versions and writes the drill bucket. The
  failover role can cause an outage: it may reboot this one database with a
  failover, fail over this one cache group, shift this one cluster away from a
  zone and start the drill's own experiments, and in the cluster drain nodes
  and delete servers. That is what it is for; it can read no secret but the
  load's token and no data. That token is an administrator's API token of the
  drilled site, valid a year at most, stored in Secrets Manager and named in no
  log. Only the platform's admins can start a pod in that namespace. Two
  limits are accepted: the drills' reader role may read every site's database
  secrets and the restore role every site's file versions, though one site is
  drilled; and the load balancer now also takes HTTPS from the cluster's own
  outbound address, so a pod in the cluster can reach the sites past
  Cloudflare's rules, as another Cloudflare customer already can (above).
- (Part 2) One critical trivy finding is accepted: the EKS API endpoint is
  public, limited to the admins' networks (decision 13). The README's "Making
  the API private" turns it off if Jeremy prefers a VPN.

## What this does not build, and why

- **The AWS accounts, purchases and the first apply**: Jeremy's, with the
  README (part 2).
- **A second region**: designed for (decision 1), not built.
- **Moving sites between regions**: later work, designed in [fleet.md](fleet.md).
- **The Pagefind index in the file store**: a follow-up; launch uses EFS.
- **Signed URLs**: rejected (decision 5).
- **An SES API mail transport**: later work, with bulk mail; until then SES is
  off, or on with its SMTP key confined, paged on and rotated (decision 6).
- **The managed node group fallback**: not needed (decision 2).
- **`rotate-secrets.sh`, one command that rotates every secret, and its
  drill** (decision 6): later work. The mail token has its script
  (`rotate-postmark-token.sh`); the others are rotated by the steps in the
  README.
- **Authenticated origin pulls**: see the security review.
- **RDS Proxy and Aurora**: rejected for now (decision 3), named upgrades.

## Parts

1. `bg16-s3-storage`: this document; `S3FileStorage`, `FILE_STORAGE` and the
   `S3_*` settings; derivatives through the store; `trovato files
   migrate-to-s3`; the storage conformance suite and the S3 serving tests
   against MinIO in CI.
2. `bg16-infra`: `deploy/aws/` (bootstrap, modules, environments), the CI
   checks (`tofu fmt`, `tofu validate`, `tflint`, `trivy config`, no static
   AWS key in any workflow, pinned `FROM` digests), Kubernetes manifests for
   EKS (External Secrets, Pod Identity, HPA, PDB), `deploy/aws/README.md`.
   As built: also the sleep profile (decision 14), the per-site layout
   (decision 15), the management environment (decision 16), round 2's open
   items (decision 17), TLS to Postgres and Redis (decision 18), and the
   security alerts as EventBridge rules to two SNS topics (page and
   morning, by email to Pushover and the admins).
3. `bg16-ops`, in two pull requests:
   - the drills (built): the restore drill with the bucket-against-rows check,
     the failover drills, their schedule and roles, the restore runbook, mail
     through Postmark, connections that survive a failover, and sizes that
     survive a lost zone;
   - paging: the write probe (`trovato_write_probe_ok`), alert rules, the
     Upptime configuration, the on call guide, the breach runbook, break
     glass, the builder image and release workflow, the rotation script and
     its drill, and the remaining security watches.

## Tests (part 1)

- `crates/kernel/tests/file_storage_conformance_test.rs`: one contract
  (`conformance`) run against `LocalFileStorage` and `S3FileStorage`: round trip
  of awkward bytes, empty files, replace, not found as a type, delete twice,
  every traversal spelling refused (not reported missing), the startup check;
  bucket prefixes keep sites apart; a missing bucket is refused by name with no
  credential in the message; the migration copies every file once with
  checksums, skips sentinels, temporary files and symbolic links, and resumes
  (a copied file kept, a stale copy replaced, a bad name reported without
  stopping the rest), against a directory and against S3.
- `crates/kernel/tests/file_storage_s3_serving_test.rs`: a whole app on
  `FILE_STORAGE=s3`: an upload lands in the bucket and not on disk, and a
  second client reads it; a private file is 404 to anonymous and served
  `private, no-store` to an admin; a public file is served `public,
  max-age=604800` with its type and `nosniff`; an unsigned request to the
  bucket for a public file's object is refused; a derivative is stored in the
  bucket, served from it, and a restricted image's derivative is still 404 to
  anonymous.
- The conformance file also proves the migration refuses a copy whose read-back
  differs (a store that keeps other bytes than it was given), and that a
  symbolic link to a directory outside is not walked into.
- `crates/kernel/tests/file_storage_s3_serving_test.rs` also proves a private
  derivative is not reached through a `%2F` style name or an original under
  `styles/`, and that Trovato's working objects are never served.
- `crates/kernel/tests/zz_file_store_cli_test.rs`: the real binary. `serve`
  with an unusable bucket exits nonzero naming it, before any database (none
  listens at the address it is given); `files migrate-to-s3` refuses without an
  S3 destination, prints its one line, and exits nonzero naming a file it
  could not copy.
- Unit tests: style names are machine names (`routes/image_style.rs`); the
  `/files/` path rule refuses Trovato's working names (`routes/file.rs`).
- `config.rs` unit tests: `FILE_STORAGE` defaults to local, reads the `S3_*`
  settings, and refuses `s3` without a bucket, an unknown store and a bad
  `S3_ALLOW_HTTP`.
- The S3 tests run against MinIO in CI (`scripts/ci-start-minio.sh`, in the
  Test and Coverage jobs) and fail, rather than skip, when it is missing there.

## Tests (B291, the streaming/import/`SERVE_UNMANAGED_FILES` follow-up)

- `crates/kernel/src/file/range.rs`: unit tests for the `Range` header parser
  and for resolving a range against a real size (the three shapes, a range
  clamped to the remainder, a range refused past the end, an empty file).
- `crates/kernel/tests/file_storage_conformance_test.rs` gained
  `range_conformance`, run against both backends: a whole read, `a-b`, `a-`,
  `-n`, a range past the end (`416`, by type), a missing file (ranged and
  not), and a traversal key.
- `crates/kernel/tests/file_serving_access_test.rs` and
  `file_storage_s3_serving_test.rs`: a single range gets `206` with the exact
  slice, `Content-Range` and `Content-Length`; an open ended and a suffix
  range both resolve against the real size; a range past the end is `416`
  naming the real size; every response carries `Accept-Ranges`; a download
  larger than one internal chunk arrives byte for byte, on a directory and
  from the bucket. A pin, using a counting `FileStorage`, that the access
  decision itself never reads a byte of the file (there is no seam to swap
  `TestApp`'s own `FileStorage` for an instrumented one, so this exercises the
  access layer directly rather than through the HTTP route, which is
  structurally guaranteed to call it first (see `routes/file.rs`).
- `crates/kernel/tests/file_record_import_s3_test.rs` (new): a file a
  migration tool already placed in the bucket, named by a `file` record,
  registers with the size measured from the bucket and the declared type, and
  is servable; a record naming a missing key, and one whose path tries `..`,
  are both refused, the second the same way on S3 as on a directory.
- `crates/kernel/tests/file_storage_s3_serving_test.rs` gained
  `serve_unmanaged_files_false_refuses_only_the_unregistered_path` and
  `unmanaged_object_is_served_by_default`: with `SERVE_UNMANAGED_FILES=false`,
  an object with no row is `404` and a registered file referenced only by an
  unpublished item is still `404` to anonymous and still served to its
  permitted viewer; the default keeps serving an unmanaged path unchanged.
- No Docker in every environment that runs these tests: CI always has MinIO
  (`scripts/ci-start-minio.sh`), and a local run with no container runtime
  starts an in-process, S3 compatible HTTP server instead
  (`crates/kernel/tests/common/fake_s3.rs`, included by path from the tests
  that need it, the same convention `common/fake_redis.rs` already used).
  It implements enough of the S3 API for `object_store`'s AWS client to drive
  for real (`PUT`, `GET` with `Range`, `HEAD`, both the per-object and the
  Bulk Delete `DELETE`), with no real SigV4 verification (there is no secret
  to check one against) beyond requiring an `Authorization` header on `GET`,
  which is enough to keep the "the bucket answers nothing to an unsigned
  request" test meaningful.

## Tests (part 2)

Each was run against `main`'s code first and failed there; the output is in
the pull request.

- `crates/kernel/tests/zz_file_store_cli_test.rs` (the real binary, against a
  stand-in S3 on a local port):
  - `serve_never_prints_the_session_token_an_s3_error_body_echoes`: S3 answers
    the startup check with a `SignatureDoesNotMatch` body that repeats the
    request and its `x-amz-security-token`; nothing printed contains the token,
    and S3's code is still named.
  - `serve_refuses_to_start_with_no_credentials`: no credential source at all
    (the instance metadata endpoint pointed at a closed port); the server exits
    nonzero, naming the bucket and "no credentials".
  - `serve_refuses_to_start_when_pod_identity_cannot_be_reached`:
    `AWS_CONTAINER_CREDENTIALS_FULL_URI` names an agent on a closed port;
    the same, and the refusal names that agent.
- `crates/kernel/tests/tls_connections_test.rs`: Postgres completes a
  verified TLS handshake; Postgres refuses a server whose certificate its root
  does not sign; the `redis` client and the session store each speak TLS to a
  `rediss://` URL, and each aborts the handshake with a server whose
  certificate no trusted authority signed (local TLS servers,
  `crates/kernel/tests/fixtures/tls/`).
- `scripts/ci-scripts-test.sh`, 21 new cases (14, then 7 from review): the static key check (fails on
  an access key ID, a session key ID, `aws-access-key-id` or
  `aws-secret-access-key` given to an action, `AWS_SECRET_ACCESS_KEY` from a
  repository secret, `AWS_ACCESS_KEY_ID` set in a run step; passes the
  repository's workflows, an OIDC role and a commented line; also fails on
  quoted names, `AWS_SESSION_TOKEN`, `aws configure set`, and in a local
  action) and the pinned image check (fails on a tag alone, a tag after
  `--platform`, a stage used before it is defined, an empty or short digest;
  passes the repository's Dockerfile, digests with an
  `ARG` registry, and stage names). `main`'s Dockerfile fails the pin check.
- `scripts/ci-scripts-test.sh`, review rounds 2 and 3: `rotate-smtp-key.sh`
  against stand-in `aws` and `kubectl` that log every delete and restart in
  order (one key rotated, every site restarted before the old key is
  deleted; a failed store deletes no key; the rerun after it deletes the
  never-stored key and rotates again; the rerun after a stored key finishes
  and never deletes it; neither key in the secret stops; a site whose
  secret never takes the new key keeps the old key and restarts nothing;
  a site with no servers yet is skipped and every other site restarted;
  a cluster it cannot reach ends the run with no key deleted; two sites,
  both restarted before the delete; the stored password is the one derived
  from the new key; 33 checks, of which round 1's script fails 7: it
  deleted the new key and kept the old, and stopped at a site not added). `deploy.sh` with `rollback.sh` against a stand-in
  `kubectl` that keeps each migrate Job by name and the Deployment's
  revisions (the migration runs before the Deployment is applied or its
  image set; a failed migration exits 1 and leaves the image and the
  manifest; a retry deletes the failed Job and runs it again; after a real
  restart, rollback goes to the release before, where `rollout undo` would
  stay on the same image; a named release; a rollback whose rollout times
  out, run again, finishes that rollback (the way back and the manifest
  follow) rather than rolling forward, and a deploy ends a rollback that
  stopped; a tag is refused;
  deploying the running release again keeps the release before as the way
  back; a rollout that does not finish fails; a cluster it cannot ask fails
  with nothing applied and the way back kept (round 6: it had read as a first
  release); 47 checks, of which round 1's scripts fail 18 and the rollback.sh
  that refused a stopped rollback fails 4; always recording
  the previous image fails 4). Removing the migration from `deploy.sh`
  fails 7 of them; ignoring its failure fails 4. `check_site` at its
  boundaries, the reserved names (the database names PostgreSQL and RDS
  have among them), and scratch's one site kept apart from production's
  (23); `add-site.sh` run again with another image than the
  site runs is refused before any call (3; without the guard, 1 fails); `has_value`, where an AWS error
  ends the script rather than reading as an empty secret, against a stand-in
  that answers only the exact query (4); `init-secrets.sh` against a stand-in
  `aws` that holds the Valkey token state: a first run rotates then sets, a
  rerun after either step finishes without a refused SET, stray SMTP keys
  are deleted before a new one, and every token sent to the cluster is the
  stored one (22; the script before round 4 fails 6, sending a fresh random
  token instead fails 4); the SMTP password of a made-up key (derived in
  Perl with the key in its environment) against a value computed
  separately and again with openssl, no program it runs given the key on
  its command line (every one is logged with its arguments), and a failing
  `perl` is an error (5); the static key check against `aws configure set`
  with a profile, a credentials file written by a step, a `#` earlier on
  the line, a comment line, a missing directory, a setting in upper case and
  `.github/actions` checked when no directory is named (7); the pin check
  against a missing Dockerfile, and `COPY --from=` and `RUN --mount=...,from=`
  naming an earlier stage (passes) or an unpinned image (fails) (4).
- The Infrastructure job (`scripts/ci-infra-check.sh`): every tofu root
  validates, tflint and trivy report nothing, a site rendered from a fixture
  of the install's outputs passes kubeconform, shellcheck passes, and every
  tofu call in the scripts names the state variables (round 3 found that
  `tofu output` fails without them), and the alert topics' key lets EventBridge
  in with no condition (round 5 found that the `aws:SourceAccount` condition
  added in round 3 would have stopped every alert; AWS does not support it
  there), and `sns:PutDataProtectionPolicy` is both refused by the guardrails
  and watched (round 6).
- Removed: the unit tests of the deleted `ImageStyleService` disk helpers
  (`cache_path_construction`, `cache_path_traversal_detected`,
  `normalize_path_resolves_parent_components`,
  `process_responsive_generates_widths`,
  `process_responsive_skips_widths_larger_than_original`). They tested code
  that no longer exists; derivatives are covered by the S3 serving tests
  (part 1).
- `deploy/aws/scripts/test-create-site.sh` (in the Infrastructure job):
  `create-site.sql` against PostgreSQL 16 as a non-superuser master: reruns,
  the app acts as the owner and runs the DDL Trovato runs while serving
  (`CREATE INDEX CONCURRENTLY`, a plpgsql trigger function, statistics,
  `ANALYZE`), the `_b` login alters, drops and replaces what `_a` made,
  passwords (the server takes SCRAM passwords on every connection, as RDS
  does: each login's own works, a wrong one is refused, a rerun sets a new
  one), and no role reaches another site, each refusal checked for its
  reason (decision 3), and neither the app (with `SET ROLE NONE`) nor the owner
  can create a database or role, and a missing password stops the script
  before any role is made, and a database that exists but is not the
  site's is refused with its privileges untouched. 32 checks; giving the app
  CREATEDB and CREATEROLE fails 2, dropping the password check fails 2, and
  dropping the ownership check fails 2. The first version of the SQL fails it;
  without the app's membership in the owner 21 checks fail (its CONNECT
  comes through the membership); without the
  PASSWORD clauses most fail. Review round 2 found four checks that could
  not fail and round 3 found that passwords were never checked (the image
  trusts 127.0.0.1); both fixed.
- `file::storage` unit tests of `redact_s3_text`: an S3 error body keeps its
  code and message and loses the rest, a body that is not S3's is withheld,
  tokens and signatures are cut from URLs and headers in any case and after
  `: `, ordinary text is left alone. The space and upper-case cases failed
  on the first version.
- `zz_file_store_cli_test.rs` also: a Pod Identity agent that accepts and
  never answers (the 5 second limit refuses the start, where the store
  check's limit would start anyway), and one that echoes the projected token
  in its error (asked, its 400 reported, the token not printed).
- Checked by hand, not in CI: the 0.105.0 image running read-only as user 10001; the recovery after a
  Postgres outage (decision 14); the create-site roles against the real
  image (decision 3). The SES SMTP password derivation, checked by hand in
  round 1, is now in CI.
