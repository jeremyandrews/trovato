# TP6: the first runs of the cold, signed in and save benchmarks

These runs prove the tools work. They are one build measured once, not a
baseline and not a before and after; nothing here is compared with
`benchmarks/baseline.json`.

- Machine and software: `system-info.txt` (Mac Studio, Apple M3 Ultra, 32
  cores; PostgreSQL 16 and Redis 7 in local containers). The machine is
  shared with other work, which was not stopped for these runs: its load
  average reached 80 right after them, so treat the spread, above all the p99
  figures, as an upper bound.
- Site: `trovato generate --items 10000 --seed 1 --admin-password
  bench-password-1`, a fresh database, blog and search plugins built by
  `scripts/ci-build-plugins.sh`.
- Server: release build, `SERVER_TIMING=all`, every rate limit raised.
- Commands: `docs/performance/MEASURING.md`'s `measure` round, with 45 s
  between parts (see "Ephemeral ports" below).

## scripts/bench.sh (whole response, milliseconds)

Warm: 200 untimed then 2000 timed requests from 8 workers, 3 runs, median
of the runs. Cold: 200 requests one at a time, each after a full clear and a
settle wait, 1 run.

| page | warm median | warm p99 | cold median | cold p99 | errors |
|---|---|---|---|---|---|
| item | 12.07 | 15.00 | 16.64 | 20.25 | 0 |
| front | 23.07 | 34.48 | 27.47 | 35.74 | 0 |
| category | 15.73 | 20.71 | 19.56 | 27.93 | 0 |
| feed | 20.42 | 29.99 | not run | not run | 0 |
| admin, signed in | 16.69 | 32.20 | 27.27 | 44.40 | 0 |

Reports: `warm.json`, `warm-admin.json`, `cold.json`, `cold-admin.json`.

## Goose (time to response headers, milliseconds, 120 s each)

| scenario | request | requests | failures | median | p99 | req/s |
|---|---|---|---|---|---|---|
| anonymous, 8 users | front | 8,564 | 0 | 22 | 32 | 71 |
| | item | 25,686 | 0 | 17 | 26 | 214 |
| | tag | 8,562 | 0 | 20 | 29 | 71 |
| | feed | 8,561 | 0 | 18 | 26 | 71 |
| anonymous, 100 users | front | 7,500 | 0 | 216 | 1,778 | 63 |
| | item | 22,350 | 0 | 245 | 2,040 | 186 |
| | tag | 7,472 | 0 | 249 | 2,089 | 62 |
| | feed | 7,445 | 0 | 132 | 1,106 | 62 |
| editor, 8 users | admin_content | 7,080 | 0 | 20 | 33 | 59 |
| | edit_form | 7,085 | 0 | 31 | 49 | 59 |
| | save | 7,085 | 0 | 80 | 121 | 59 |

Reports: `anonymous-8.md`/`.json`, `anonymous-100.md`/`.json`,
`editor-8.md`/`.json`. At 100 users the server delivered fewer requests a
second than at 8 (373 against 428 in total) at more than ten times the
median latency, so at 100 users requests were mostly queueing. These two
points do not say where between 8 and 100 users throughput peaks: that needs
a sweep of user counts, on a machine nothing else is using. The feed answered
every request with `200` in both runs; the burst of `500`s seen on the feed
before did not occur.

`save` is the form post plus the item page it redirects to, and counts only
when that page says the item with the new title has been updated. The
database agrees: after the run, 8 items (one per virtual user) carry a
`TP6 load test save <user>-<n>` title, and 7,099 revisions carry such a
title (the 7,085 counted saves plus those made before Goose's metrics reset
at the end of its start up phase).

## Cold against warm, per request

`server-timing.txt` has the `Server-Timing` breakdown of one cold and two
warm requests per page.

| page | cold queries | warm queries | cold cache misses | warm cache misses |
|---|---|---|---|---|
| item | 22 | 14 | 168 of 169 | 158 of 169 |
| front | 20 | 15 | 230 of 239 | 214 of 239 |
| category | 24 | 17 | 226 of 237 | 215 of 237 |
| admin, signed in | 17 | 11 | 671 of 679 | 618 of 679 |

`performance_counts.toml`'s `item.anonymous.cold` row is 21 queries with 14
of 15 cache gets missing, and `item.anonymous.warm` 13 queries with 2
misses: the cold item here (22 queries, every get but one missing) is that
row on a bigger site, and warm saves the same 8 queries. Two findings for
later fixes, not acted on here:

- **Most cache gets miss even warm.** A warm item page makes 169 cache
  gets and 158 of them miss, every time; the test fixture's small site
  makes 15. Something on a generated site (likely one lookup per comment
  or per comment author) asks a cache that never fills.
- **Ephemeral ports.** The kernel opens a new Redis connection for each
  rate limit check, each session index update and each cache generation
  bump (`redis_conn::bounded_connection`). A signed in run at 8 workers
  therefore leaves thousands of sockets in TIME_WAIT, and macOS's 16,384
  ephemeral ports run out: the first attempt at these runs lost its server
  connections that way (`Can't assign requested address`, os error 49) and
  was discarded. With 45 s pauses every timed request above succeeded, but
  the server still logged 3,530 such failures during the warm signed in run
  (the rate limiter then lets the request through) and 48,775 during the
  editor run, 12,137 of them failed cache generation bumps after a save, so
  under that load other servers would not have heard of those saves.
