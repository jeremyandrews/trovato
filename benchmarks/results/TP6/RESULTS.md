# TP6 pod run

First real runs of the new benchmark tools, against `bench_10k` (10,000
items, seed 1, `trovato generate --items 10000 --seed 1 --admin-password
bench-password-1`), on this pod. `system-info.txt` has the host. These are
pod numbers, for proving the tools work, never a baseline (`benchmarks/baseline.json`
is untouched).

Only `trovato_blog` and `trovato_search` were built and loaded (the same two
`docs/performance-tests.md`'s own fixture harness uses), copied into an
isolated `PLUGINS_DIR` alongside their built `.wasm`, the way
`scripts/ci-build-plugins.sh` builds them (`cargo build -p trovato_blog -p
trovato_search --target wasm32-wasip1 --release`). The server ran with
`SERVER_TIMING=all` and every rate-limit bucket the runs below touch raised
(see "Rate limits" below).

## scripts/bench.sh, warm

3 runs, 2000 requests, 8 workers (`admin` run separately, since it needs
`--login`).

| page | median ms | p99 ms | errors |
|---|---|---|---|
| front | 210.98 | 389.62 | 0 |
| item | 91.76 | 100.49 | 0 |
| feed | 210.22 | 394.35 | 0 |
| category | 93.29 | 101.56 | 0 |
| admin | 87.65 | 102.69 | 0 |

## scripts/bench.sh, cold (`--cold`)

1 run, 30 requests (reduced from the 200 default to keep this pod's own
smoke run short; each cold request costs a cache clear and a two-part settle
wait, roughly 2 seconds, by design: `clear_cold`'s own settle wait on top of
`trovato cache clear`'s own, so a `--clear-command` that does not wait
itself still cannot race the next timed request). A future fix's own before
and after run uses the 200-request default (`docs/performance/MEASURING.md`).

| page | median ms | p99 ms | errors |
|---|---|---|---|
| item | 12.75 | 23.88 | 0 |
| front | 26.51 | 33.44 | 0 |
| category | 15.15 | 21.15 | 0 |
| admin | 37.08 | 50.28 | 0 |

### Cold really misses the caches

`SERVER_TIMING=all`, the same item, right after `trovato cache clear`
against right after (warm):

| | queries | cache gets | cache misses |
|---|---|---|---|
| cold | 18 | 13 | 10 |
| warm | 13 | 13 | 2 |

`tests/fixtures/performance_counts.toml`'s `item.anonymous.cold` row (a 40
post fixture site) shows 14 misses against this site's 10; the same order of
magnitude, the gap explained by a different site shape (10,000 posts, a
much bigger generated tag and comment set) rather than caches not actually
being cold.

## Goose (`benchmarks/load-test`, binary `loadtest`)

120 seconds each, after users ramped up.

| scenario | users | requests | failures | notes |
|---|---|---|---|---|
| anonymous | 8 | 6,897 | 0 | front, item (weighted 3x), tag, feed |
| anonymous | 100 | 7,608 | 3 (0.04%) | 2 `feed` 500s (BL-164, out of scope), 1 `tag` 404 (new, see below) |
| editor | 8 | 8,231 (2,746 saves) | 3 saves (0.11%) | signs in, views the list, saves a changed title through the real form |

Full reports: `anonymous-8.md`/`.json`, `anonymous-100.md`/`.json`,
`editor-8.md`/`.json`.

### BL-164, confirmed

`anonymous` at 100 users reproduced the feed's known 500s under a burst
(BL-164): 2 of 1,261 `feed` requests. Reported, not hidden, and out of
scope for this pull request (the task that fixes it is its own).

### A new, much rarer anonymous failure

The same 100-user run also saw one `tag` request answer 404 (1 of 1,271).
Not BL-164 (a different status, a different route) and not reproduced on a
second look at the report; noted here rather than silently folded into
BL-164's count. Also out of scope: finding its cause is a kernel change.

### The save check caught 3 real ambiguous saves

3 of 2,746 `POST save` requests answered `200` but did not show this
save's own title on the content list afterward; `save_succeeded` correctly
counted them as failures rather than successes. With 8 editors able to pick
the same few most-recently-changed rows (`/admin/content`'s own default
sort), a save can land between two others on the same row; this is the
"never on a bare 200" rule (`benchmarks/load-test/src/main.rs`'s
`save_succeeded`) catching a real race, not the synthetic stale-form-token
case its own unit tests use. The database confirms real saves landed:

```
select count(*) as changed_titles, count(distinct id) as distinct_items
  from item where title like 'TP6 load test save%';
 changed_titles | distinct_items
----------------+----------------
              4 |              4
```

(4, not more: later saves on the same few hot rows overwrite an earlier
save's own title, which is exactly the race above; every individual save
that returned a 200 and was counted a success did show its own title in
that response, which is all `save_succeeded` claims.)

## Rate limits raised

Beyond the three the task named (`TROVATO_RATE_LIMIT_PAGE`,
`TROVATO_RATE_LIMIT_STATIC`, `TROVATO_RATE_LIMIT_SEARCH`), the `editor`
scenario's sign-in and saves also need `TROVATO_RATE_LIMIT_LOGIN` (default 5
a minute, which a handful of concurrent virtual users signing in at once
already exceeds) and `TROVATO_RATE_LIMIT_FORMS` (default 30 a minute, which
`POST /admin/content/{id}/edit` falls under) raised too, or the editor
scenario measures the rate limiter, not the save path. `TROVATO_RATE_LIMIT_API`
was raised as well for headroom. `docs/performance/MEASURING.md` names all
of these.
