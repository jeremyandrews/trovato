# Kernel performance baseline

The first set of numbers measured the way `docs/performance/PLAN.md`'s Method
says, on one named host, for one pinned kernel commit. Every later
performance fix, and the plan's final run, measures against these. Every
number below is copied from a report committed under
`benchmarks/results/B5-73280b2c/`, named in the table's Source column; each
report also holds every run's own figures.

- **Kernel commit (BASE):** `73280b2cb31b43231f2fa192c72c00184df3b2c0`, the
  merge of TP6 (`[TP6] Benchmark: cold requests, signed in pages and real
  saves (#550)`). No commit tagged TP2, TP3, TP4, TP5, TP7 or TP8 had merged
  when this was measured.
- **Measured:** 2026-12-09 to 2026-12-11 (UTC). Every timestamp is in each
  scale point's `run-log.txt`.

## Host

- **Machine:** `kw1.pozza`, a worker of the home k3s cluster. It is a KVM
  guest on `epyc.pozza`, a Proxmox host with two AMD EPYC 7302 16 core
  processors (64 hardware threads).
- **The guest:** 8 vCPU (`lscpu`: AMD EPYC 7302 16-Core Processor, one thread
  per core as the guest sees it, KVM), 62 GiB RAM, no swap, Fedora Linux 44,
  kernel 6.19.10, k3s v1.36.5. Kubernetes allocatable: 7 CPU, 60 GiB.
- **Disk:** the guest's local SSD (`/dev/sda3`, 120 GB, non-rotational),
  through k3s `local-path` volumes. Under the sustained writes of
  generating a site or building the field index it delivered about 40 MB/s,
  with PostgreSQL waiting on WAL writes.
- **Layout:** one pod, three containers sharing its network: `postgres:16`,
  `redis:7`, and a workbench (`rust:1.97.0-bookworm`) that built the kernel
  and ran the server and every load tool. No CPU or memory requests or
  limits. So the load generator shares the 8 vCPU with the server and the
  database, and every warm run with 8 workers or more keeps all 8 busy.
- **What else ran:** nothing else on `kw1` but the cluster's DaemonSets (CSI
  node plugins, log and metrics agents). No load test ran on any node of the
  host (no `goose-` namespace, no `role=load` pod), and no Jellyfin trial
  was running. The other guests on `epyc.pozza` did run: `kw2` (Roon), `kw3`
  (Plex, a Trovato site), `kw4` (Minecraft), and guests outside the cluster.
  Their load is recorded as **neighbor load**: the host's busy hardware
  threads minus `kw1`'s own, from the cluster's Prometheus. It is logged at
  the end of every measured part in `run-log.txt` from the 1 million scale
  point on; for the 10 thousand parts, and the 10 million warm signed in run
  whose end line was lost, it was read back from Prometheus afterwards
  (`neighbor-load.txt` in those scale points' directories). Over the kept
  runs it ranged from 2.3 to 12.1 (it includes about 3 of the host's own
  overhead under load), so each scale point below states its own range; it
  reached 20 to 23 while Plex transcoded.
- `node-placement.txt` lists, from the cluster's metrics, every pod `kw1`
  ran over the whole measurement (its DaemonSets and the bench pod), and
  shows no load test pod anywhere and Minecraft only on `kw4`.
- `system-info.txt` holds the node description, `lscpu`, `free -h`,
  `uname -a`, the toolchain and server versions and the PostgreSQL settings.

## Software

- PostgreSQL 16.16 (`postgres:16`), every setting at the image's default:
  `shared_buffers` 128 MB, `work_mem` 4 MB, `effective_cache_size` 4 GB,
  `max_wal_size` 1 GB, `max_connections` 100, `jit` on. `/dev/shm` was a
  2 GiB memory volume instead of a container's 64 MiB.
- Redis 7.4.12 (`redis:7`), defaults.
- rustc 1.97.0, cargo 1.97.0, as `rust-toolchain.toml` pins. Release builds
  of `trovato-kernel` and `trovato-loadtest` (`bench`, and `loadtest` with
  the `goose` feature); plugins built by `scripts/ci-build-plugins.sh`, as CI
  builds them.
- The kernel's own defaults: `DATABASE_MAX_CONNECTIONS` 10, `SERVER_TIMING`
  unset.

## Method, as run

Sites: `trovato generate --items N --seed 1 --admin-password
bench-password-1` (defaults: as many comments as items, 500 tags, 1,000
members), one database per scale point, kept for the whole run.

| Scale point | Generation wall time | `pg_database_size` |
|---|---|---|
| 10 thousand items | 13 s | 53,607,447 bytes (51 MB) |
| 1 million items | 1,917 s | 3,121,077,271 bytes (2,976 MB) |
| 10 million items | 34,350 s | 30,462,475,287 bytes (28 GB) |

The 1 million and 10 million sites were generated while the host was busy
(neighbor load about 20), so their times are upper bounds.

Server, one per scale point, restarted between them with Redis's non-session
keys emptied: `trovato serve` with `TROVATO_RATE_LIMIT_PAGE`, `_STATIC`,
`_SEARCH`, `_LOGIN`, `_FORMS` and `_API` all 100000000 and `SERVER_TIMING`
unset. Then, against it, in this order (`scripts/measure.sh` beside the
reports holds the exact commands):

1. warm, anonymous: `scripts/bench.sh --pages "front item feed category" --runs 3 --requests 2000`;
2. warm, signed in: `scripts/bench.sh --pages admin --login gen_admin:bench-password-1 --runs 3 --requests 2000`;
3. cold, anonymous: `scripts/bench.sh --cold --pages "item front category" --runs 3` (200 requests a run);
4. cold, signed in: `scripts/bench.sh --cold --pages admin --login gen_admin:bench-password-1 --runs 3`;
5. search: `scripts/bench.sh --pages search --runs 3 --requests 50`;
6. a rerun, labelled, of every page with a run whose p99 was more than twice its median: warm pages 3 runs of twice the requests, cold pages 1 run of twice the requests;
7. Goose `anonymous` at 8, 32 and 100 users, then `editor` at 8 users, each 3 runs of 120 s after every user started (`--increase-rate` equal to the users);
8. once, at 10 thousand items: `cargo test -p trovato-kernel --test performance_test -- --test-threads=1`, the CI query count gate. 29 passed, 1 ignored (`performance_test.log`).

Anonymous and signed in pages run separately, as `docs/performance/MEASURING.md`
does it, because `--login` signs every page of its run in: an item page
measured with the administrator's cookie is not the page a visitor gets.

`scripts/bench.sh` times the whole response; Goose times to the response
headers. A row's p50 and p99 are the median over its 3 runs of each run's
median and p99. The req/s column is Goose's rate for that request inside its
scenario's mix (the `anonymous` mix asks for an item three times as often as
each other page), not a page measured alone.

## Results

Result compares the measured p50 and p99 with the target; "missed" names
which missed, and "not measured" names a target this method did not
measure. No throughput target is judged: the plan's throughput is a page's
own single node rate, and no run measured a page alone at full rate. The
req/s shown is that page's share of a Goose scenario's mix, where the other
pages of the mix (for the editor, the admin content list it browses before
every save) set the pace, so it is context, not a verdict. The cold item
page has no rate at all: a cold request runs one at a time after its caches
are emptied and the server settles, so a rate over a cold run would measure
the settling, not the page. The gather listing row's p99 target is 60
ms at 10 thousand and 1 million items and 150 ms at 10 million, as the plan
sets it.

### 10 thousand items

Database `trovato_10k`; reports in `benchmarks/results/B5-73280b2c/10k/`.
Measured 2026-12-09 02:20 to 06:50 UTC. Neighbor load (`10k/neighbor-load.txt`)
2.5 to 5.5 for the first runs, the cold reruns and the Goose `anonymous`
runs; 6.3 and 6.9 for the warm reruns; 9.0 to 9.3 for the Goose `editor`
runs.

| Scenario | Target p50 ms | Target p99 ms | Target req/s | Measured p50 ms | Measured p99 ms | Measured req/s within its scenario mix | Errors | Result | Source |
|---|---|---|---|---|---|---|---|---|---|
| Anonymous warm item page | 8 | 25 | 400 | 17.45 | 57.82 | 99.0 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | `warm-anonymous.json` item; req/s: Goose `item`, anonymous, 8 users |
| Anonymous cold item page | 15 | 50 | 150 | 10.76 | 74.39 | not measured | 0 | missed (p99); not measured: throughput | `cold-anonymous.json` item; a cold request runs alone, one at a time |
| Gather listing page (tag page) | 15 | 60 | 150 | 30.15 | 89.45 | 33.0 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | `warm-anonymous.json` category; req/s: Goose `tag`, anonymous, 8 users |
| Authenticated editor page (admin content list) | 20 | 80 | 100 | 51.06 | 227.27 | 37.5 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | `warm-admin.json` admin; req/s: Goose `admin_content`, editor, 8 users |
| Item save (authenticated editor) | 40 | 150 | 50 | 97.00 | 725.00 | 37.5 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | Goose `save`, editor, 8 users (form post plus the page it redirects to, to its headers) |

| Goose anonymous | users | total req/s | item p50 ms | item p99 ms | failures |
|---|---|---|---|---|---|
| anonymous | 8 | 198.1 | 22 | 81 | 0 |
| anonymous | 32 | 222.8 | 114 | 700 | 0 |
| anonymous | 100 | 258.9 | 371 | 1253 | 0 |

Throughput from 8 to 100 users: +31 percent (outside the plan's 20 percent).

| Page (scripts/bench.sh) | mode | median ms | p99 ms | errors | report |
|---|---|---|---|---|---|
| category | warm | 30.15 | 89.45 | 0 | `warm-anonymous.json` |
| feed | warm | 58.78 | 166.00 | 0 | `warm-anonymous.json` |
| front | warm | 50.97 | 142.17 | 0 | `warm-anonymous.json` |
| item | warm | 17.45 | 57.82 | 0 | `warm-anonymous.json` |
| category | cold | 17.10 | 106.44 | 0 | `cold-anonymous.json` |
| front | cold | 23.93 | 108.60 | 0 | `cold-anonymous.json` |
| item | cold | 10.76 | 74.39 | 0 | `cold-anonymous.json` |
| admin | warm, signed in | 51.06 | 227.27 | 0 | `warm-admin.json` |
| admin | cold, signed in | 23.11 | 102.28 | 0 | `cold-admin.json` |
| search | warm, `--requests 50` | 32.24 | 112.15 | 0 | `search.json` |
| admin | 10k rerun requests 400, cold, 400 requests, 1 run(s) | 20.32 | 110.75 | 0 | `cold-admin-rerun-400.json` |
| category | 10k rerun requests 400, cold, 400 requests, 1 run(s) | 22.90 | 101.78 | 0 | `cold-anonymous-rerun-400.json` |
| front | 10k rerun requests 400, cold, 400 requests, 1 run(s) | 32.33 | 141.38 | 0 | `cold-anonymous-rerun-400.json` |
| item | 10k rerun requests 400, cold, 400 requests, 1 run(s) | 11.30 | 72.95 | 0 | `cold-anonymous-rerun-400.json` |
| admin | 10k rerun requests 4000, warm, 4000 requests, 3 run(s) | 64.81 | 234.58 | 0 | `warm-admin-rerun-4000.json` |
| category | 10k rerun requests 4000, warm, 4000 requests, 3 run(s) | 41.74 | 162.50 | 0 | `warm-anonymous-rerun-4000.json` |
| feed | 10k rerun requests 4000, warm, 4000 requests, 3 run(s) | 107.94 | 323.01 | 0 | `warm-anonymous-rerun-4000.json` |
| front | 10k rerun requests 4000, warm, 4000 requests, 3 run(s) | 94.00 | 286.11 | 0 | `warm-anonymous-rerun-4000.json` |
| item | 10k rerun requests 4000, warm, 4000 requests, 3 run(s) | 25.56 | 100.68 | 0 | `warm-anonymous-rerun-4000.json` |
| category | 10k diagnostic, fresh server, warm, 2000 requests, 3 run(s) | 167.54 | 334.57 | 0 | `warm-anonymous-diagnostic-fresh-server.json` |
| feed | 10k diagnostic, fresh server, warm, 2000 requests, 3 run(s) | 328.97 | 566.89 | 0 | `warm-anonymous-diagnostic-fresh-server.json` |
| front | 10k diagnostic, fresh server, warm, 2000 requests, 3 run(s) | 300.69 | 503.57 | 0 | `warm-anonymous-diagnostic-fresh-server.json` |
| item | 10k diagnostic, fresh server, warm, 2000 requests, 3 run(s) | 102.92 | 218.74 | 0 | `warm-anonymous-diagnostic-fresh-server.json` |

### 1 million items

Database `trovato_1m`; reports in `benchmarks/results/B5-73280b2c/1m/`.
Measured 2026-12-09 22:32 to 2026-12-10 02:05 UTC, on a server started after
the item field index was built; neighbor load 3.5 to 7.7 for every part but the
second and third Goose `editor` runs (10.5 and 8.2).

| Scenario | Target p50 ms | Target p99 ms | Target req/s | Measured p50 ms | Measured p99 ms | Measured req/s within its scenario mix | Errors | Result | Source |
|---|---|---|---|---|---|---|---|---|---|
| Anonymous warm item page | 8 | 25 | 400 | 16.29 | 77.04 | 36.8 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | `warm-anonymous.json` item; req/s: Goose `item`, anonymous, 8 users |
| Anonymous cold item page | 15 | 50 | 150 | 10.32 | 87.38 | not measured | 0 | missed (p99); not measured: throughput | `cold-anonymous.json` item; a cold request runs alone, one at a time |
| Gather listing page (tag page) | 15 | 60 | 150 | 124.00 | 876.98 | 12.3 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | `warm-anonymous.json` category; req/s: Goose `tag`, anonymous, 8 users |
| Authenticated editor page (admin content list) | 20 | 80 | 100 | 297.23 | 1730.42 | 7.9 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | `warm-admin.json` admin; req/s: Goose `admin_content`, editor, 8 users |
| Item save (authenticated editor) | 40 | 150 | 50 | 268.00 | 1036.00 | 7.8 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | Goose `save`, editor, 8 users (form post plus the page it redirects to, to its headers) |

| Goose anonymous | users | total req/s | item p50 ms | item p99 ms | failures |
|---|---|---|---|---|---|
| anonymous | 8 | 73.6 | 32 | 151 | 0 |
| anonymous | 32 | 71.2 | 309 | 1237 | 0 |
| anonymous | 100 | 83.4 | 971 | 3293 | 0 |

Throughput from 8 to 100 users: +13 percent (within the plan's 20 percent).

| Page (scripts/bench.sh) | mode | median ms | p99 ms | errors | report |
|---|---|---|---|---|---|
| category | warm | 124.00 | 876.98 | 0 | `warm-anonymous.json` |
| feed | warm | 48.04 | 204.79 | 0 | `warm-anonymous.json` |
| front | warm | 49.71 | 500.24 | 0 | `warm-anonymous.json` |
| item | warm | 16.29 | 77.04 | 0 | `warm-anonymous.json` |
| category | cold | 58.43 | 506.43 | 0 | `cold-anonymous.json` |
| front | cold | 22.11 | 202.87 | 0 | `cold-anonymous.json` |
| item | cold | 10.32 | 87.38 | 0 | `cold-anonymous.json` |
| admin | warm, signed in | 297.23 | 1730.42 | 0 | `warm-admin.json` |
| admin | cold, signed in | 103.45 | 820.48 | 0 | `cold-admin.json` |
| search | warm, `--requests 50` | 5157.97 | 7536.00 | 0 | `search.json` |
| admin | 1m rerun requests 400, cold, 400 requests, 1 run(s) | 177.29 | 908.28 | 0 | `cold-admin-rerun-400.json` |
| category | 1m rerun requests 400, cold, 400 requests, 1 run(s) | 58.89 | 535.22 | 0 | `cold-anonymous-rerun-400.json` |
| front | 1m rerun requests 400, cold, 400 requests, 1 run(s) | 22.82 | 215.29 | 0 | `cold-anonymous-rerun-400.json` |
| item | 1m rerun requests 400, cold, 400 requests, 1 run(s) | 11.20 | 81.75 | 0 | `cold-anonymous-rerun-400.json` |
| admin | 1m rerun requests 4000, warm, 4000 requests, 3 run(s) | 313.07 | 1275.75 | 0 | `warm-admin-rerun-4000.json` |
| category | 1m rerun requests 4000, warm, 4000 requests, 3 run(s) | 123.09 | 849.08 | 0 | `warm-anonymous-rerun-4000.json` |
| feed | 1m rerun requests 4000, warm, 4000 requests, 3 run(s) | 49.62 | 335.97 | 0 | `warm-anonymous-rerun-4000.json` |
| front | 1m rerun requests 4000, warm, 4000 requests, 3 run(s) | 43.76 | 161.16 | 0 | `warm-anonymous-rerun-4000.json` |
| item | 1m rerun requests 4000, warm, 4000 requests, 3 run(s) | 14.86 | 31.88 | 0 | `warm-anonymous-rerun-4000.json` |

### 10 million items

Database `trovato_10m`; reports in `benchmarks/results/B5-73280b2c/10m/`.
Measured 2026-12-10 13:00 to 2026-12-11 00:38 UTC, on a server started after
the item field index was built. Neighbor load 2.3 for the warm anonymous
runs, 8.3 over the five and a half hour warm signed in run
(`10m/neighbor-load.txt`), then 8 to 12 from 19:00 on (the cold runs, search, the reruns and the
Goose runs): those figures are upper bounds. The admin content list's
timing comes with 1,365 failed requests and cannot be trusted until they are
explained (below). Search has no JSON report: `scripts/bench.sh` writes none
when a run has no successful request.

| Scenario | Target p50 ms | Target p99 ms | Target req/s | Measured p50 ms | Measured p99 ms | Measured req/s within its scenario mix | Errors | Result | Source |
|---|---|---|---|---|---|---|---|---|---|
| Anonymous warm item page | 8 | 25 | 400 | 20.51 | 38.63 | 8.2 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | `warm-anonymous.json` item; req/s: Goose `item`, anonymous, 8 users |
| Anonymous cold item page | 15 | 50 | 150 | 34.57 | 120.49 | not measured | 0 | missed (p50, p99); not measured: throughput | `cold-anonymous.json` item; a cold request runs alone, one at a time |
| Gather listing page (tag page) | 15 | 150 | 150 | 427.19 | 1336.04 | 2.8 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | `warm-anonymous.json` category; req/s: Goose `tag`, anonymous, 8 users |
| Authenticated editor page (admin content list) | 20 | 80 | 100 | 17522.46 | 44925.65 | 0.3 | 1365 | missed (p50, p99); not measured: throughput alone (req/s is the mix share); errors: timing not trusted until explained | `warm-admin.json` admin; req/s: Goose `admin_content`, editor, 8 users, `--timeout 300` (the default runs could not start) |
| Item save (authenticated editor) | 40 | 150 | 50 | 342.00 | 964.00 | 0.3 | 0 | missed (p50, p99); not measured: throughput alone (req/s is the mix share) | Goose `save`, editor, 8 users, `--timeout 300` (the default runs could not start) (form post plus the page it redirects to, to its headers) |

| Goose anonymous | users | total req/s | item p50 ms | item p99 ms | failures |
|---|---|---|---|---|---|
| anonymous | 8 | 16.5 | 155 | 403 | 0 |
| anonymous | 32 | 17.0 | 1499 | 4358 | 0 |
| anonymous | 100 | 18.1 | 1565 | 17957 | 22 |

Throughput from 8 to 100 users: +10 percent (within the plan's 20 percent).

| Page (scripts/bench.sh) | mode | median ms | p99 ms | errors | report |
|---|---|---|---|---|---|
| category | warm | 427.19 | 1336.04 | 0 | `warm-anonymous.json` |
| feed | warm | 41.27 | 65.24 | 0 | `warm-anonymous.json` |
| front | warm | 40.30 | 146.69 | 0 | `warm-anonymous.json` |
| item | warm | 20.51 | 38.63 | 0 | `warm-anonymous.json` |
| category | cold | 474.45 | 1250.33 | 0 | `cold-anonymous.json` |
| front | cold | 81.15 | 196.33 | 0 | `cold-anonymous.json` |
| item | cold | 34.57 | 120.49 | 0 | `cold-anonymous.json` |
| admin | warm, signed in | 17522.46 | 44925.65 | 1365 | `warm-admin.json` |
| admin | cold, signed in | 8415.84 | 12425.17 | 0 | `cold-admin.json` |
| category | 10m rerun requests 400, cold, 400 requests, 1 run(s) | 678.11 | 1190.73 | 0 | `cold-anonymous-rerun-400.json` |
| front | 10m rerun requests 400, cold, 400 requests, 1 run(s) | 50.65 | 215.16 | 0 | `cold-anonymous-rerun-400.json` |
| item | 10m rerun requests 400, cold, 400 requests, 1 run(s) | 32.61 | 134.04 | 0 | `cold-anonymous-rerun-400.json` |
| category | 10m rerun requests 4000, warm, 4000 requests, 3 run(s) | 939.49 | 2448.13 | 0 | `warm-anonymous-rerun-4000.json` |
| feed | 10m rerun requests 4000, warm, 4000 requests, 3 run(s) | 209.27 | 461.15 | 0 | `warm-anonymous-rerun-4000.json` |
| front | 10m rerun requests 4000, warm, 4000 requests, 3 run(s) | 183.62 | 428.14 | 0 | `warm-anonymous-rerun-4000.json` |
| item | 10m rerun requests 4000, warm, 4000 requests, 3 run(s) | 70.61 | 210.35 | 0 | `warm-anonymous-rerun-4000.json` |
| search | warm, `--requests 50` | not measurable | not measurable | 149 of 150 | `search.stdout.txt`: runs 1 and 2 had no successful request; run 3 had one, 57,424.51 ms |

## What broke or stood out under load

Each of these is reported, not fixed: this baseline changes no kernel code.

- **Listing and editor pages grow with item count.** The plan expects every
  target to hold flat as items grow. Warm medians: the tag page
  (`/blog/tag/topic-1`) 30.15 ms at 10 thousand, 124.00 ms at 1 million,
  427.19 ms at 10 million; the admin content list 51.06 ms, 297.23 ms and
  17,522.46 ms. The item page stays between 16 and 21 ms at every scale.
- **The admin content list fails at 10 million.** Warm, signed in: 1,365
  of the 2,000 timed requests of its third run failed. The server log
  (`10m/serve.log.xz`) has, during that run, `failed to list content
  error=failed to count the admin content page` (150 times), `Database pool
  utilization at 100% (10/10 connections active)` (212 times), `failed to
  save form state` and `pool timed out while waiting for an open
  connection`; across the scale point `/admin/content` answered 236 `500`s
  and 615 `303`s (signed out). Goose's `editor` scenario could not start at
  all with its default 60 s request timeout: its setup request to
  `/admin/content` timed out, so it found no editable item
  (`goose-editor-8-run1.stdout.txt`: "the first page of /admin/content listed
  0 editable items"). The labelled `--timeout 300` runs are the 10 million
  item save figures.
- **Search (BL-165).** 32.24 ms median at 10 thousand, 5,157.97 ms at 1
  million. At 10 million 149 of the 150 timed requests failed, after about 10
  s each (`500`, one `403`), and the one that succeeded took 57,424.51 ms
  (`10m/search.stdout.txt`; `scripts/bench.sh` wrote no JSON, since runs 1
  and 2 had no successful request, so the scale point has no median or p99
  for search). The server log has `search failed
  error=failed to find the rows plugins decide` (64 times) and `failed to
  count search results` (6 times) with the pool at 10 of 10 connections.
- **Tag page `500`s at 10 million and 100 users.** Goose `anonymous`, 100
  users: 22 of the tag page's requests answered `500` across the 3 runs
  (`goose-anonymous-100-run2.md` and `-run3.md`).
- **The feed (BL-164).** `/blog/feed.xml` answered every request with `200`
  at every scale point, in `scripts/bench.sh` and in Goose; the burst of
  `500`s BL-164 describes did not occur.
- **The first start after `trovato generate` builds the item field index.**
  `generate` queues the build and the first `trovato serve` runs it: at 1
  million items it took from 20:30 to 22:30 on 2026-12-09, at 10 million
  10 h 37 min (`10m/run-log-field-index-build.txt`), filling `filter_values`
  in 256 slices at about 40 MB/s of disk writes, then building the index
  without locking the table. While it ran at 1 million the tag page took 5,089.11 ms at
  its median, and 11 of its requests and 1 item page request failed (the
  server log shows the tag page answering `500` after a 10 s statement;
  `1m-during-field-index-build/`). Those runs are kept as evidence and are
  not the baseline: every number in the tables above was measured after the
  build finished, on a freshly started server.
- **Concurrency.** Total Goose `anonymous` throughput from 8 to 100 users
  stayed within 20 percent at 1 and 10 million items and rose 31 percent at
  10 thousand, but every request's latency grew roughly with the user count
  (item p99 81 ms at 8 users against 1,253 ms at 100, at 10 thousand): at 8
  users the 8 vCPU are already busy, so more users queue.
- **Warm slower than cold.** A warm run's 8 workers and the server share the
  same 8 vCPU, so a warm request waits for CPU; a cold request runs alone.
  At 10 thousand items the item page is 17.45 ms warm and 10.76 ms cold.

## Noise and reruns

The rule for a run whose p99 is more than twice its median: rerun that page
once with twice the requests, keep both, labelled. Almost every page tripped
it, at every scale point; the reruns are in the "every other page" tables
with their label, and each has its own JSON. Two departures from the rule,
both leaving runs that qualified without a rerun:

- Pages with a median over 1 s at 10 million (the admin content list, whose
  first warm signed in run had a 16,777 ms median and a 42,379 ms p99) were
  not rerun: they miss their targets many times over and a rerun at that
  speed would take most of a day.
- Search was left out of the rerun step at every scale point. At 10
  thousand items its runs qualified (p99 81.70, 115.45 and 112.15 ms against
  medians of 32.24, 31.02 and 34.93 ms) and were not rerun; at 1 million no
  run qualified; at 10 million it had no figures to rerun. `scripts/measure.sh`
  now includes search in the rerun step.

Neighbor load moved the numbers. At 10 thousand items the first warm run
(02:20, neighbor load about 3 to 5) gave the item page 17.45 ms; the rerun at
05:14 (neighbor load about 6 to 7) gave 25.56 ms; a diagnostic run at 08:22,
while Plex on `kw3` used 9 to 10 threads and the neighbor load was about 20,
gave 102.92 ms (`warm-anonymous-diagnostic-fresh-server.json`, kept and
labelled, not the baseline). The 10 million parts after 19:00 ran at a
neighbor load of 8 to 12 (each part's figure is in `10m/run-log.txt`), so
those parts, its cold runs and its Goose runs among them, are upper bounds. A
later run on this host should log the same neighbor load and compare only
runs taken at a similar one.

## What this does not measure

No CDN, reverse proxy or TLS in front of the server; one node, with the load
generator on the same 8 vCPU as the server and the database; generated
content (short posts, two tags each, numbered comments), not a real site's;
one host, shared with other guests whose load this run could record but not
stop. PostgreSQL ran with its stock settings (128 MB `shared_buffers`) on a
64 GB machine. Nothing here is comparable with a number taken on another
machine, including the Mac Studio runs in `benchmarks/results/TP6/`.

## Files

`benchmarks/results/B5-73280b2c/`:

- `system-info.txt`: the host and the software.
- `10k/`, `1m/`, `10m/`: per scale point, every `scripts/bench.sh` JSON report
  and its printed output, every Goose run's Markdown and JSON report and its
  output, `run-log.txt` (every part's start and end, with the neighbor load
  over it), `generate.log`, and the server's log (`serve.log.xz`). `10k/`
  also has `performance_test.log`; `10m/` has the field index build's log.
- `1m-during-field-index-build/`: the first 1 million attempt, stopped,
  evidence for the field index finding.
- `10k/neighbor-load.txt`, `10m/neighbor-load.txt`: neighbor load for the
  parts whose `run-log.txt` end line lacks it, read back from Prometheus.
- `node-placement.txt`: every pod `kw1` ran during the measurement.
- `scripts/`: the scripts that ran the measurement (`measure.sh`, `gen.sh`,
  `perftest.sh`), checked the node (`quiet.sh`, `neighbor.sh`, through the
  `k` and `wb` wrappers) and built these tables from the reports
  (`tables.py`, `summarize.py`), with their tests (`test_scripts.sh`,
  `test_tables.py`). After the run they were made to stop on a failure
  they used to log and carry on past: the scripts as run are at commit
  `8eb043e2`, and `scripts/README.md` lists what changed.
