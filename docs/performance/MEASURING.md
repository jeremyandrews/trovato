# Measuring a performance fix: before and after

Every performance fix in `docs/performance/PLAN.md`'s First fixes ships with
before and after numbers for the scenario it targets, taken on one machine
against one database (the Guardrails rule). This page is the exact set of
commands for that: two builds, one database, warm and cold runs of
`scripts/bench.sh`, and the Goose scenarios at fixed users and run time, in
the order before, after, before, so the reader also sees how much the
numbers move with nothing changed.

## One time setup

Two checkouts side by side: `after` is the fix's branch, `before` is the
commit it starts from. Each builds into its own target directory, so one
build can never overwrite the other's binary, and each server runs from its
own checkout, so it renders its own templates.

```sh
cd after                                   # the fix's branch
git worktree add ../before "$(git merge-base origin/main HEAD)"
for dir in . ../before; do
  (cd "$dir" &&
   CARGO_TARGET_DIR="$PWD/target" cargo build --release -p trovato-kernel &&
   CARGO_TARGET_DIR="$PWD/target" ./scripts/ci-build-plugins.sh)
done
BEFORE="$(cd ../before && pwd)"
AFTER="$(pwd)"
```

`scripts/ci-build-plugins.sh` builds the plugins (the blog and search ones
among them) the way CI does and copies each into `plugins/`, where the
server's default `PLUGINS_DIR` finds it.

One database and one Redis for both builds, kept between runs. Every command
below reads these two variables, the server's and the tools' alike:

```sh
export DATABASE_URL=postgres://localhost/bench_10k
export REDIS_URL=redis://127.0.0.1:6379     # a Redis only this site uses
createdb bench_10k
"$AFTER/target/release/trovato" generate --items 10000 --seed 1 \
  --admin-password bench-password-1
```

`--cold` deletes every Redis key but the cache generations and the sessions
(a cold request as [the performance tests](../performance-tests.md#keeping-the-counts-deterministic)
define it), so
`REDIS_URL` must name a Redis that holds nothing but this site.

## Start the server

The build being measured, from its own checkout. Every rate limit bucket a
run would hit is raised (`login` and `forms` for the signed in pages and the
saves), and `SERVER_TIMING=all` adds the per request breakdown to every
response's `Server-Timing` header:

```sh
serve() {   # serve "$BEFORE" or serve "$AFTER"
  (cd "$1" &&
   TROVATO_RATE_LIMIT_PAGE=100000000 TROVATO_RATE_LIMIT_STATIC=100000000 \
   TROVATO_RATE_LIMIT_SEARCH=100000000 TROVATO_RATE_LIMIT_LOGIN=100000000 \
   TROVATO_RATE_LIMIT_FORMS=100000000 TROVATO_RATE_LIMIT_API=100000000 \
   SERVER_TIMING=all PORT=3000 \
   exec target/release/trovato serve)
}
```

Start it in its own terminal (or in the background) and stop it before
starting the other build.

## One round: every scenario against the running build

`<ID>` is the fix's own name, `<label>` one of `before-1`, `after`,
`before-2`, and `<build>` the checkout of the build that is running
(`$BEFORE` or `$AFTER`). The tools always come from the `after` checkout;
only the server and the cache clear change with the build.

```sh
measure() {   # measure <label> <build>
  label=$1 build=$2 out=benchmarks/results/<ID>
  mkdir -p "$out"

  # Warm, anonymous: steady state, 200 untimed then 2000 timed requests
  # from 8 workers, 3 runs.
  scripts/bench.sh --pages "front item feed category" --runs 3 \
    --label "$label" --out "$out/warm-$label.json"

  # Warm, signed in: the editor's content list as the administrator
  # (performance_counts.toml's admin_content.admin rows).
  scripts/bench.sh --pages admin --login gen_admin:bench-password-1 --runs 3 \
    --label "$label" --out "$out/warm-admin-$label.json"

  # Cold, anonymous: one request at a time, each after a full clear by the
  # running build's own binary and a settle wait (about 2 s a request).
  scripts/bench.sh --pages "item front category" --cold --runs 1 \
    --clear-command "$build/target/release/trovato cache clear" \
    --label "$label" --out "$out/cold-$label.json"

  # Cold, signed in.
  scripts/bench.sh --pages admin --cold --runs 1 \
    --login gen_admin:bench-password-1 \
    --clear-command "$build/target/release/trovato cache clear" \
    --label "$label" --out "$out/cold-admin-$label.json"

  # Goose: fixed users and run time.
  for users in 8 100; do
    cargo run --release -p trovato-loadtest --features goose --bin loadtest -- \
      --host http://127.0.0.1:3000 \
      --scenarios anonymous --users "$users" --increase-rate "$users" \
      --run-time 120s \
      --report-file "$out/anonymous-$users-$label.md" \
      --report-file "$out/anonymous-$users-$label.json"
  done
  TROVATO_ADMIN_PASSWORD=bench-password-1 \
    cargo run --release -p trovato-loadtest --features goose --bin loadtest -- \
      --host http://127.0.0.1:3000 \
      --scenarios editor --users 8 --increase-rate 8 --run-time 120s \
      --report-file "$out/editor-8-$label.md" \
      --report-file "$out/editor-8-$label.json"
}
```

On macOS, wait about 45 s between the parts of a round (a `sleep 45`
before each command). The server opens a new Redis connection for each rate
limit check and session update, so a signed in run leaves thousands of
sockets waiting to close, and macOS has only 16,384 ports to give out: run
the next part too soon and the server's Redis connections fail
(`Can't assign requested address`), which `benchmarks/results/TP6/RESULTS.md`
records. Read the server's log for that warning after every round.

The Goose load test sits behind the `trovato-loadtest` crate's `goose`
feature, so it is never built with the rest of the workspace: Goose turns on
features of crates the kernel shares, and Cargo would build the kernel with
them too (`benchmarks/load-test/Cargo.toml` says which).

`--login` signs every page of its run in, which is why the anonymous and the
signed in pages are separate runs: an item page measured with the
administrator's cookie is a different page from the one a visitor gets.

## The order: before, after, before

```sh
serve "$BEFORE" &   # wait for http://127.0.0.1:3000/health/live
measure before-1 "$BEFORE"
kill %1
serve "$AFTER" &
measure after "$AFTER"
kill %1
serve "$BEFORE" &
measure before-2 "$BEFORE"
kill %1
```

Two runs of one unchanged build always differ a little; the gap between
`before-1` and `before-2` is that noise, and a change smaller than it is not
the fix's effect.

The `editor` scenario's saves change titles in the database, which every
later round then reads. That is the same for each round, so the comparison
holds, but generate a new database before the next fix's rounds.

## What each report says

`scripts/bench.sh` prints, and writes with `--out`, the median and p99 per
page over the runs, every run's figures, the error count and whether the run
was cold. `--compare` compares with `benchmarks/baseline.json` instead,
which this page never writes.

Goose reports, per named request (`front`, `item`, `tag`, `feed`, `search`,
`admin_content`, `edit_form`, `save`), how many succeeded and failed, the
rate and the latency percentiles, in Markdown and JSON. A `save` counts only
when the page it lands on says the item with the new title has been
updated, so its failure count is part of the item save target, not only its
latency. Goose times each request to its response headers; `scripts/bench.sh`
times the whole body, so the two are not compared with each other.

Any error in a run means its timing cannot be trusted until the error is
explained.

## Record

Under `benchmarks/results/<ID>/`: every report above, a `system-info.txt`
from the machine both builds ran on, and a short `RESULTS.md`: one table of
median and p99 per page or scenario for `before-1`, `after` and `before-2`,
with the error counts.

```sh
{ uname -a
  sysctl -n machdep.cpu.brand_string hw.ncpu hw.memsize 2>/dev/null ||
    { lscpu; free -h; }
  rustc --version; cargo --version
  git -C "$BEFORE" rev-parse HEAD; git -C "$AFTER" rev-parse HEAD
} > benchmarks/results/<ID>/system-info.txt
```

Add the PostgreSQL and Redis server versions by hand, and say where they ran.

`benchmarks/results/TP6/` is the first such folder: the runs that proved
these tools, one build only, not a baseline.

## Next phases

This is the first step of load testing as a regular check, not the last:

- **Wider scenarios.** More page kinds (a gather with filters, comments,
  the API), other roles than the administrator, uploads, and the 1 million
  and 10 million item scale points `PLAN.md` names.
- **Load runs in CI.** A scheduled job on a fixed runner that runs these
  scenarios and compares with the last accepted run, with the reports as
  artifacts. The stable request names and the JSON reports are what such a
  job reads.
- **Why a request was slow.** The kernel's request telemetry (tracing
  target `trovato::telemetry`) joined to the slow requests of a run, so a
  slow result arrives with its queries, cache misses and plugin calls
  instead of only a number.
