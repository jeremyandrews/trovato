The benchmark tools can now measure what the performance plan's Targets
table names: a cold request, a signed in editor page, and a real item save
under concurrent load.

`scripts/bench.sh` and the `bench` binary (`benchmarks/load-test`) gained
`--cold`: before every timed request it runs `trovato cache clear` (or
`--clear-command`, so the clear comes from the build being measured),
deletes every Redis key but the cache generations and the sessions, and
waits for every server to settle; requests then run one at a time with no
warmup, and only the request is timed. Every session survives the clear,
not just the benchmark's own. `--login NAME:PASSWORD` signs in through the
real login form and carries the session, and a new `admin` page measures
`/admin/content`, which needs it. `--out FILE` gives a before and an after
run each their own report, and `--compare` still reads
`benchmarks/baseline.json`, written before cold mode existed, as a warm run.
Timed requests no longer follow redirects, so a signed in page whose
session was lost counts as an error instead of timing the login page.

`benchmarks/load-test/src/main.rs`'s hand rolled load tool, whose write
requests only hit `/health`, is now a Goose load test with three scenarios:
`anonymous` (front page, the newest item, a tag page and the feed),
`search`, and `editor`, which signs in, views the content list, and saves
an item with a changed title through the real form. Each editor claims an
item of its own, so no two virtual users race on one row, and a save counts
only when the page it lands on says the item with the new title has been
updated: a validation error answers `200` with the title echoed back, so a
status alone proves nothing. The form reading and the save check are tested
against pages saved from a running server.

`docs/performance/MEASURING.md` is new: the exact commands a performance
fix runs for its before and after numbers, two builds each in its own
target directory, warm and cold, anonymous and signed in, in the order
before, after, before. `benchmarks/results/TP6/` holds the first runs.
