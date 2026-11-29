# Measuring a performance fix: before and after

Every performance fix in `docs/performance/PLAN.md`'s First fixes ships with
before and after numbers from the same host, the same database, the same
pod, for the scenario the fix targets (the Guardrails rule). This page is the
exact command line for that: two builds, one database, warm and cold runs of
`scripts/bench.sh`, and the Goose scenarios at fixed users and run time, in
an order that also shows how much the numbers drift with nothing changed.

## One time setup

```sh
rustup target add wasm32-wasip1
cargo build --release -p trovato-kernel

# The plugins a bench run needs (the same two every fixture site uses,
# docs/performance-tests.md): built the way CI builds them
# (scripts/ci-build-plugins.sh), copied where PLUGINS_DIR points.
cargo build -p trovato_blog -p trovato_search --target wasm32-wasip1 --release
mkdir -p plugins/trovato_blog plugins/trovato_search
cp target/wasm32-wasip1/release/trovato_blog.wasm plugins/trovato_blog/
cp target/wasm32-wasip1/release/trovato_search.wasm plugins/trovato_search/

# One database per scale point, kept: a second generate against the same
# site is a no-op, any other non-empty database is refused.
createdb bench_10k
DATABASE_URL=postgres://localhost/bench_10k \
  target/release/trovato generate --items 10000 --seed 1 --admin-password bench-password-1
```

## The before build

From the merge base of the fix's branch (the commit the fix changes, before
its own changes land):

```sh
git worktree add /tmp/before <merge-base-sha>
(cd /tmp/before && cargo build --release -p trovato-kernel)
```

## Start the server, both builds the same way

Raise every rate-limit bucket a bench run would otherwise hit, turn on the
full `Server-Timing` breakdown, and point at the kept database. `page`,
`static` and `search` bound the read scenarios; the `editor` Goose scenario
and `--login` also need `login` (default 5 a minute, which a handful of
virtual users signing in at once already exceeds) and `forms` (default 30 a
minute, which `POST /admin/content/{id}/edit` falls under) raised too, or
the run measures the rate limiter instead of the save path:

```sh
TROVATO_RATE_LIMIT_PAGE=100000000 TROVATO_RATE_LIMIT_STATIC=100000000 \
TROVATO_RATE_LIMIT_SEARCH=100000000 TROVATO_RATE_LIMIT_LOGIN=100000000 \
TROVATO_RATE_LIMIT_FORMS=100000000 TROVATO_RATE_LIMIT_API=100000000 \
SERVER_TIMING=all \
DATABASE_URL=postgres://localhost/bench_10k PLUGINS_DIR=./plugins \
  <build>/target/release/trovato serve
```

`<build>` is `/tmp/before` for the before run and the repository checkout for
the after run.

## Warm and cold, scripts/bench.sh

Run **before, after, before** in that order: three runs of the same
unchanged scenario show how much the numbers move with nothing to measure,
so a gap between the two "before" runs is read as noise, not the fix's own
effect.

```sh
# Warm: steady state, 2000 requests, 3 runs.
scripts/bench.sh --pages "front item feed category" --runs 3 --requests 2000 \
  --label before-1 --out benchmarks/results/<ID>/warm-before-1.json
scripts/bench.sh --pages "front item feed category" --runs 3 --requests 2000 \
  --label after --out benchmarks/results/<ID>/warm-after.json
scripts/bench.sh --pages "front item feed category" --runs 3 --requests 2000 \
  --label before-2 --out benchmarks/results/<ID>/warm-before-2.json

# The editor page needs a signed-in session.
scripts/bench.sh --pages admin --login gen_admin:bench-password-1 --runs 3 \
  --label before-1 --out benchmarks/results/<ID>/admin-before-1.json
scripts/bench.sh --pages admin --login gen_admin:bench-password-1 --runs 3 \
  --label after --out benchmarks/results/<ID>/admin-after.json
scripts/bench.sh --pages admin --login gen_admin:bench-password-1 --runs 3 \
  --label before-2 --out benchmarks/results/<ID>/admin-before-2.json

# Cold: one request at a time, a full cache clear and settle wait before
# each, 200 requests.
scripts/bench.sh --pages "item front category admin" --cold \
  --login gen_admin:bench-password-1 --runs 3 \
  --label before-1 --out benchmarks/results/<ID>/cold-before-1.json
scripts/bench.sh --pages "item front category admin" --cold \
  --login gen_admin:bench-password-1 --runs 3 \
  --label after --out benchmarks/results/<ID>/cold-after.json
scripts/bench.sh --pages "item front category admin" --cold \
  --login gen_admin:bench-password-1 --runs 3 \
  --label before-2 --out benchmarks/results/<ID>/cold-before-2.json
```

`--cold` also needs `target/release/trovato` on the path its
`--clear-command` default names (`target/release/trovato cache clear`); pass
`--clear-command "/tmp/before/target/release/trovato cache clear"` when
measuring the before build from a worktree, so the clear binary matches the
server it is clearing, not whichever `target/release/trovato` the shell
finds first.

## The Goose scenarios, fixed users and run time

Also before, after, before:

```sh
for label in before-1 after before-2; do
  cargo run --release -p trovato-loadtest -- --host http://127.0.0.1:3000 \
    --scenarios anonymous --users 8 --run-time 2m \
    --report-file benchmarks/results/<ID>/anonymous-8-$label.md \
    --report-file benchmarks/results/<ID>/anonymous-8-$label.json

  cargo run --release -p trovato-loadtest -- --host http://127.0.0.1:3000 \
    --scenarios anonymous --users 100 --run-time 2m \
    --report-file benchmarks/results/<ID>/anonymous-100-$label.md \
    --report-file benchmarks/results/<ID>/anonymous-100-$label.json

  TROVATO_ADMIN_PASSWORD=bench-password-1 \
    cargo run --release -p trovato-loadtest -- --host http://127.0.0.1:3000 \
    --scenarios editor --users 8 --run-time 2m \
    --report-file benchmarks/results/<ID>/editor-8-$label.md \
    --report-file benchmarks/results/<ID>/editor-8-$label.json
done
```

Each run reports success and failure counts and p50/p95/p99 per named
request (`front`, `item`, `tag`, `feed`, `search`, `admin_content`,
`edit_form`, `save`); `save`'s own success rate is the item-save target's
proof, not just its latency, since a rejected form answers `200` too.

## Record

Under `benchmarks/results/<ID>/` (`<ID>` the fix's own name, as the `TP6`
run's own reports sit under `benchmarks/results/TP6/`): every JSON and
Markdown report above, `system-info.txt` from the host both builds ran on:

```sh
lscpu > benchmarks/results/<ID>/system-info.txt
nproc >> benchmarks/results/<ID>/system-info.txt
free -h >> benchmarks/results/<ID>/system-info.txt
uname -a >> benchmarks/results/<ID>/system-info.txt
rustc --version >> benchmarks/results/<ID>/system-info.txt
cargo --version >> benchmarks/results/<ID>/system-info.txt
postgres --version >> benchmarks/results/<ID>/system-info.txt
```

and a short `RESULTS.md`: one table of median and p99 per page or scenario,
before (both runs, so the reader sees the drift), after, and the change; the
error count per page or scenario, since a non-zero one means the timing
cannot be trusted until it is explained (BL-164's feed failures are the
known case).

## Why this order, and these pieces

- **Before, after, before**, never just before and after: two numbers always
  differ a little, and without a second before run there is no way to tell a
  real regression or win from the pod's own noise.
- **The same database both builds.** `trovato generate` is deterministic for
  the same arguments, but two different databases (even with the same
  arguments) are two different sets of random identifiers, timings and query
  plans PostgreSQL chose; the fix's own effect must be the only thing that
  changed.
- **`--out` and `--report-file` are repeatable** (`bench`'s `--out`, Goose's
  own `--report-file`), so one run writes both the fix's own numbered report
  and, when asked, `benchmarks/baseline.json` at the same time; this page
  never asks for `benchmarks/baseline.json` itself, which stays whatever a
  standing baseline run last wrote (`docs/performance/PLAN.md`'s Baseline
  run section).
- **Cold and warm are separate runs**, not one run reading both: a cold
  request's own clear and settle wait would otherwise land inside a warm
  run's timed window.
