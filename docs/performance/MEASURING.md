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

`scripts/ci-build-plugins.sh` builds the plugins (the trovato_blog and search ones
among them) the way CI does and copies each into `plugins/`, where the
server's default `PLUGINS_DIR` finds it.

One generated site, kept as a template, and one Redis for both builds.
Every round starts from a fresh copy of the template (see below), so no
round reads what an earlier round's saves wrote. Every command reads these
two variables, the server's and the tools' alike:

```sh
export DATABASE_URL=postgres://localhost/bench_10k
export REDIS_URL=redis://127.0.0.1:6379     # a Redis only this site uses
createdb bench_10k_seed
DATABASE_URL=postgres://localhost/bench_10k_seed \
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
serve() {   # serve "$BEFORE" or serve "$AFTER", run in the background
  cd "$1" &&
  TROVATO_RATE_LIMIT_PAGE=100000000 TROVATO_RATE_LIMIT_STATIC=100000000 \
  TROVATO_RATE_LIMIT_SEARCH=100000000 TROVATO_RATE_LIMIT_LOGIN=100000000 \
  TROVATO_RATE_LIMIT_FORMS=100000000 TROVATO_RATE_LIMIT_API=100000000 \
  SERVER_TIMING=all PORT=3000 \
  exec target/release/trovato serve
}
```

`round`, below, starts it in the background, where `exec` makes the
background job the server itself, so `kill` and `wait` reach it.

## One round: every scenario against the running build

`<ID>` is the fix's own name, `<label>` one of `before-1`, `after`,
`before-2`, and `<build>` the checkout of the build that is running
(`$BEFORE` or `$AFTER`). The tools always come from the `after` checkout;
only the server and the cache clear change with the build.

`measure` runs in a subshell with `set -e`, so the first part that fails
(`scripts/bench.sh` exits non-zero when any request failed) ends the round
instead of leaving it half measured. Each part starts with `sleep 45`; see
"Ephemeral ports" below.

```sh
measure() (   # measure <label> <build>
  set -e
  label=$1 build=$2 out=benchmarks/results/<ID>
  mkdir -p "$out"
  export TROVATO_ADMIN_PASSWORD=bench-password-1

  # Warm, anonymous: steady state, 200 untimed then 2000 timed requests
  # from 8 workers, 3 runs.
  sleep 45; scripts/bench.sh --pages "front item feed category" --runs 3 \
    --label "$label" --out "$out/warm-$label.json"

  # Warm, signed in: the editor's content list as the administrator
  # (performance_counts.toml's admin_content.admin rows).
  sleep 45; scripts/bench.sh --pages admin --login gen_admin:bench-password-1 --runs 3 \
    --label "$label" --out "$out/warm-admin-$label.json"

  # Cold, anonymous: one request at a time, each after a full clear by the
  # running build's own binary and a settle wait (about 2 s a request).
  sleep 45; scripts/bench.sh --pages "item front category" --cold --runs 1 \
    --clear-command "$build/target/release/trovato cache clear" \
    --label "$label" --out "$out/cold-$label.json"

  # Cold, signed in.
  sleep 45; scripts/bench.sh --pages admin --cold --runs 1 \
    --login gen_admin:bench-password-1 \
    --clear-command "$build/target/release/trovato cache clear" \
    --label "$label" --out "$out/cold-admin-$label.json"

  # Goose: fixed users and run time.
  for users in 8 100; do
    sleep 45
    cargo run --release -p trovato-loadtest --features goose --bin loadtest -- \
      --host http://127.0.0.1:3000 \
      --scenarios anonymous --users "$users" --increase-rate "$users" \
      --run-time 120s \
      --report-file "$out/anonymous-$users-$label.md" \
      --report-file "$out/anonymous-$users-$label.json"
  done
  sleep 45
  cargo run --release -p trovato-loadtest --features goose --bin loadtest -- \
    --host http://127.0.0.1:3000 \
    --scenarios search --users 8 --increase-rate 8 --run-time 120s \
    --report-file "$out/search-8-$label.md" \
    --report-file "$out/search-8-$label.json"
  sleep 45
  cargo run --release -p trovato-loadtest --features goose --bin loadtest -- \
    --host http://127.0.0.1:3000 \
    --scenarios editor --users 8 --increase-rate 8 --run-time 120s \
    --report-file "$out/editor-8-$label.md" \
    --report-file "$out/editor-8-$label.json"
)
```

A search takes seconds on a 20,000,000 post site (`scripts/bench.sh`
leaves it out by default for that reason); at that scale give the `search`
scenario fewer users, or leave it out of rounds whose fix does not touch
search.

**Ephemeral ports.** On macOS the 45 s pauses matter. The server opens a new
Redis connection for each rate limit check and session update, so a signed
in run leaves thousands of sockets waiting to close, and macOS has only
16,384 ports to give out: run the next part too soon and the server's Redis
connections fail (`Can't assign requested address`), which
`benchmarks/results/TP6/RESULTS.md` records. Read the server's log for that
warning after every round.

The Goose load test sits behind the `trovato-loadtest` crate's `goose`
feature, so it is never built with the rest of the workspace: Goose turns on
features of crates the kernel shares, and Cargo would build the kernel with
them too (`benchmarks/load-test/Cargo.toml` says which).

`--login` signs every page of its run in, which is why the anonymous and the
signed in pages are separate runs: an item page measured with the
administrator's cookie is a different page from the one a visitor gets.

## The order: before, after, before

Each round restores the database from the template, starts the build,
waits until it answers, measures, and stops it, waiting until it has
exited before the next round starts. A round that fails stops the sequence:

```sh
round() {   # round <label> <build>
  dropdb --if-exists bench_10k && createdb -T bench_10k_seed bench_10k || return 1
  serve "$2" & pid=$!
  until curl -sf http://127.0.0.1:3000/health/live >/dev/null; do
    kill -0 "$pid" 2>/dev/null || { echo "the $1 server exited" >&2; return 1; }
    sleep 1
  done
  measure "$1" "$2"; status=$?
  kill "$pid"; wait "$pid"
  return "$status"
}
# Plain calls, never `round ... && round ...`: bash ignores `set -e` in
# anything run as part of a `&&` list, so measure would not stop at a failure.
round before-1 "$BEFORE"; test $? -eq 0 || exit 1
round after "$AFTER"; test $? -eq 0 || exit 1
round before-2 "$BEFORE"; test $? -eq 0 || exit 1
```

Put the functions and these lines in one script and run it with `bash`.

Two runs of one unchanged build always differ a little; the gap between
`before-1` and `before-2` is that noise, and a change smaller than it is not
the fix's effect.

The `editor` scenario's saves add revisions and change titles, which is why
every round starts from the template: otherwise each later round would read
more revisions than the one before it, and the gap between the two `before`
rounds would be the database growing, not noise.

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
