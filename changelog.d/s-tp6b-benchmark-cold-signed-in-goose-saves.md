The benchmark tools can now measure what the performance plan's Targets
table names: a cold request, a signed in editor page, and a real item save
under concurrent load.

`scripts/bench.sh` and the `bench` binary (`benchmarks/load-test`) gained
`--cold` (one request at a time, a full cache clear and settle wait before
each, no warmup), `--login NAME:PASSWORD` (sign in through the real login
form and carry the session), and a repeatable `--out FILE` so a before and
an after run can each keep their own report. A new `admin` page measures
`/admin/content`, which needs `--login` since it is a signed in page.

`benchmarks/load-test/src/main.rs`'s hand rolled load tool, whose write
requests used to just hit `/health`, is now a Goose load test with three
scenarios: `anonymous` (front page, the newest item, a tag page and the
feed), `search`, and `editor`, which signs in, views the content list, and
saves an item with a changed title through the real form. A save counts as
a success only when the response actually redirected and shows the new
title, never on a bare 200, since a stale form answers one of those too.

docs/performance/MEASURING.md is new: the exact commands a performance fix
runs for its before and after numbers. docs/performance/PLAN.md and
docs/performance-tests.md are updated to match, and the plan's First fixes 6
and 7 are marked done.
