# TP12: warm pages hit the cache, before and after

- Machine: `system-info.txt` (a cloud pod, 8 AMD cores, 31 GiB; PostgreSQL 16
  and Redis 7 in the same pod, shared with the builds and the load tools).
  Timings belong to this pod and are compared only with each other.
- Builds: release, kernel plus the plugins `scripts/ci-build-plugins.sh`
  builds. Before is `090e90aa` (origin/main at the merge base); after is
  this branch at `c338aaf9`.
- Site: `trovato generate --items 10000 --seed 1 --admin-password
  bench-password-1` into a template database, restored fresh for each round.
- Server: `SERVER_TIMING=all`, the `page`, `static`, `search`, `login`,
  `forms` and `api` rate limits raised, as `docs/performance/MEASURING.md`
  says.
- Order: before-1, after, before-2, each round the `measure` set of
  MEASURING.md limited to the scenarios this change targets: warm `front
  item feed category` (3 runs of 2000 timed requests from 8 workers after 200
  untimed), warm signed in `admin` (3 runs), cold `item front` and cold signed
  in `admin` (200 requests one at a time, each after a full clear), Goose
  `anonymous` and `editor` at 8 users for 120 s. 15 s between parts.
- "No measurable change" means the after figure differs from the mean of the
  two before runs by less than the two before runs differ from each other.
  The change is after against that mean.

## Cache misses of one warm request (`cache-*.md`)

| Page | Gets before | Misses before | Gets after | Misses after |
|---|---:|---:|---:|---:|
| item (anonymous) | 171 | 160 | 169 | 0 |
| front | 239 | 216 | 239 | 0 |
| category | 237 | 217 | 237 | 0 |
| feed | 30 | 0 | 30 | 0 |
| `/admin/content` (signed in) | 799 | 737 | 799 | 0 |

before-1 and before-2 gave identical counts. Cold misses were not broken
down per cache here; the performance fixture's cold item page goes from 14
misses of 15 gets to 12 of 13.

## `scripts/bench.sh` (whole response, milliseconds)

| Page | Warm or cold | before-1 p50 | before-1 p99 | after p50 | after p99 | before-2 p50 | before-2 p99 | Change p50 | Errors |
|---|---|---:|---:|---:|---:|---:|---:|---|---:|
| item | warm | 90.80 | 103.13 | 84.52 | 94.39 | 88.75 | 101.12 | -5.9% (befores 2.3% apart) | 0 |
| front | warm | 292.22 | 396.11 | 289.26 | 390.62 | 211.22 | 385.26 | no measurable change | 0 |
| category | warm | 91.34 | 102.58 | 88.74 | 99.79 | 88.02 | 105.12 | no measurable change | 0 |
| feed | warm | 293.50 | 399.78 | 291.70 | 396.58 | 213.94 | 391.82 | no measurable change | 0 |
| admin, signed in | warm | 99.95 | 452.41 | 96.77 | 117.18 | 95.95 | 121.84 | no measurable change | 0 |
| item | cold | 17.44 | 24.94 | 15.37 | 21.86 | 15.51 | 20.41 | no measurable change | 0 |
| front | cold | 33.61 | 43.66 | 32.15 | 40.35 | 29.98 | 39.44 | no measurable change | 0 |
| admin, signed in | cold | 28.90 | 47.71 | 27.96 | 46.16 | 25.76 | 42.41 | no measurable change | 0 |

Reports: `warm-*.json`, `warm-admin-*.json`, `cold-*.json`,
`cold-admin-*.json`. Warm pages at 8 workers saturate this pod's 8 cores
(server, PostgreSQL and the load tool share them), so warm figures are
mostly queueing; the cold figures, one request at a time, show the cost of a
single request. The warm `front` and `feed` medians of before-1 and before-2
differ by a quarter, which is this pod's noise under saturation.

## Goose, 8 users, 120 s (time to response headers, milliseconds)

| Scenario | Request | before-1 p50 / p99 | after p50 / p99 | before-2 p50 / p99 | Change p50 | Requests (b1 / after / b2) | Failures (b1 / after / b2) |
|---|---|---|---|---|---|---|---|
| anonymous | item | 100 / 200 | 97 / 189 | 97 / 191 | no measurable change | 3,325 / 3,751 / 3,803 | 0 / 0 / 0 |
| anonymous | front | 202 / 301 | 198 / 293 | 196 / 293 | no measurable change | 1,111 / 1,257 / 1,274 | 0 / 0 / 0 |
| anonymous | tag | 115 / 208 | 108 / 202 | 106 / 200 | no measurable change | 1,109 / 1,252 / 1,269 | 0 / 0 / 0 |
| anonymous | feed | 198 / 297 | 185 / 216 | 120 / 224 | no measurable change | 1,110 / 1,252 / 1,267 | 0 / 0 / 0 |
| editor | admin_content | 102 / 200 | 97 / 196 | 98 / 122 | no measurable change | 3,028 / 3,470 / 3,409 | 0 / 0 / 0 |
| editor | edit_form | 112 / 281 | 103 / 206 | 104 / 200 | no measurable change | 3,020 / 3,463 / 3,401 | 0 / 0 / 0 |
| editor | save | 82 / 387 | 81 / 301 | 81 / 383 | not comparable | 3,020 / 3,463 / 3,401 | 2,780 / 3,219 / 3,161 |

Reports: `anonymous-8-*.md`/`.json`, `editor-8-*.md`/`.json`.

The `save` failures are `429` from the site wide write limit
(`rate_limit.site_writes`, 1,200 a minute for the whole site), which
MEASURING.md's `serve` does not raise: about 240 saves succeeded in each
round, in every build alike, and the rest were refused before any work, so
the `save` timings measure refusals and are not compared. Every other
request answered `200`. MEASURING.md should raise
`TROVATO_RATE_LIMIT_SITE_WRITES` too; that is a follow up, not part of this
change.

## Reading it

The change makes every warm page's misses go to zero, because they were
counted wrongly (a known absence) or looked up something that could never be
found. The item page also runs one statement fewer. In time, only the warm
item page moved by more than the gap between the two before runs (about 6%
faster); everything else is within this pod's noise.
