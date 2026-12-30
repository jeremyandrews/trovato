#!/usr/bin/env bash
#
# The final full verification: every unit, integration and doc test, with the
# integration binaries run in parallel lanes instead of one after another.
#
#   ./scripts/test-all.sh                # LANES lanes (default below)
#   ./scripts/test-all.sh --lanes 1      # one lane, on $DATABASE_URL itself:
#                                        # the single database run CONTRIBUTING.md
#                                        # asks for after touching shared fixtures
#   ./scripts/test-all.sh --threads 3    # libtest threads per binary (default 4)
#
# What it does:
#   1. Builds every test binary once (`cargo test --workspace --no-run`).
#   2. Splits the integration binaries into lanes with the partition of
#      scripts/ci-test-shard.sh (asked of it through PLAN_FILE, not copied),
#      so a lane is what a CI shard is. `cluster_test` is left out, as it is
#      there: it needs the two node harness.
#   3. Gives each lane its own database (`<name>_lane<k>`, created when missing;
#      the test fixture migrates it) and its own Redis database index (`/<k>`),
#      so lanes share neither rows nor cache generations.
#   4. Runs the lanes at once, each running its binaries one after another the
#      way cargo would: the package directory as working directory,
#      CARGO_MANIFEST_DIR set, RUSTC_BOOTSTRAP=1 for the test process only so
#      `--report-time` works, RUST_TEST_THREADS=4 as in a CI shard.
#   5. Runs the unit tests under cargo-nextest and the doc tests with cargo.
#   6. Fails when any binary fails, and prints one summary.
#
# Needs: cargo, jq, awk, git, psql, redis-cli (only to prove the lanes' Redis
# indexes apart; skipped without it), the WASM plugins built once per checkout
# with scripts/ci-build-plugins.sh, and PostgreSQL and Redis at $DATABASE_URL
# and $REDIS_URL. Bash 3.2 safe.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

LANES="${LANES:-3}"
THREADS="${RUST_TEST_THREADS:-4}"
# alongside: the unit and doc tests run while the lanes do. after: when they end.
UNITS="${UNITS:-alongside}"
while [ $# -gt 0 ]; do
  case "$1" in
    --lanes) LANES="${2:?--lanes needs a number}"; shift 2 ;;
    --threads) THREADS="${2:?--threads needs a number}"; shift 2 ;;
    --units) UNITS="${2:?--units needs alongside or after}"; shift 2 ;;
    -h | --help) sed -n 2,30p "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
case "$LANES" in '' | *[!0-9]* | 0) echo "--lanes must be a positive number" >&2; exit 2 ;; esac
# Lane k uses Redis database k. Databases 6 to 9 belong to zz_operator_cli_test,
# which claims one per test and empties it; 10 is the quiet database
# (QUIET_REDIS_DB in crates/kernel-test-common/src/own_site.rs), read by servers
# that must hear no cache generation bump, so nothing writes a generation there;
# and 11 to 15 belong to tests that give themselves one and empty it (the scale
# measurements of tenant_isolation_test 11, 14 and 15, the generation tests 12,
# the performance tests 13), so a lane there would have its data emptied under it.
MAX_LANES=5
if [ "$LANES" -gt "$MAX_LANES" ]; then
  echo "--lanes must be at most $MAX_LANES: Redis databases 6 to 15 are kept for tests that empty them" >&2
  exit 2
fi

: "${DATABASE_URL:?DATABASE_URL must be set (see CONTRIBUTING.md)}"
: "${REDIS_URL:?REDIS_URL must be set (see CONTRIBUTING.md)}"
if ! ./scripts/ci-database-role.sh --check > /dev/null 2>&1; then
  echo "NOTE: DATABASE_URL connects as a superuser, so a test that needs one passes here and fails in CI." >&2
  echo "      ./scripts/ci-database-role.sh --check says why, UPGRADING.md how to change it." >&2
fi
if [ ! -f "$ROOT/plugins/trovato_blog/trovato_blog.wasm" ]; then
  echo "The WASM test plugins are not built. Run ./scripts/ci-build-plugins.sh once, then this." >&2
  exit 1
fi

OUT="$ROOT/target/test-all"
rm -rf "$OUT"
mkdir -p "$OUT"
echo 1 > "$OUT/units.rc"; echo 0 > "$OUT/units.wall" # until the unit run records its own
START=$(date +%s)

# ---- 1. build ---------------------------------------------------------------

echo "== Building every test binary =="
cargo test --workspace --no-run --message-format=json > "$OUT/build.json"
BUILT=$(date +%s)
# <target> TAB <package dir> TAB <executable>, integration targets only (tabs, so a checkout path with spaces survives).
jq -r 'select(.reason == "compiler-artifact" and .profile.test == true
              and .executable != null and (.target.kind | index("test")))
       | [.target.name, (.manifest_path | sub("/Cargo.toml$"; "")), .executable] | @tsv' \
  "$OUT/build.json" | sort -u > "$OUT/binaries.txt"
if [ ! -s "$OUT/binaries.txt" ]; then
  echo "::error::cargo built no integration test binary; refusing to pass vacuously" >&2
  exit 1
fi

# ---- 2. partition -----------------------------------------------------------

# The CI weights are CI runners' times. The previous run on this machine left its
# own (target/test-all-weights.txt), a better guide to this machine's long poles
# (field_index_test is 70 s on CI and several minutes on a small pod); a first
# run, or WEIGHTS set by the caller, uses the file it is given.
HISTORY="$ROOT/target/test-all-weights.txt"
if [ -z "${WEIGHTS:-}" ] && [ -r "$HISTORY" ]; then
  export WEIGHTS="$HISTORY"
  echo "Partitioning by the times of the last run here ($HISTORY)."
fi

k=1
while [ "$k" -le "$LANES" ]; do
  PLAN_FILE="$OUT/lane$k.plan" SHARD=$k TOTAL_SHARDS=$LANES "$ROOT/scripts/ci-test-shard.sh" > "$OUT/lane$k.partition.log" 2>&1 \
    || { cat "$OUT/lane$k.partition.log"; exit 1; }
  k=$((k + 1))
done
echo "Built in $((BUILT - START)) s; $(wc -l < "$OUT/binaries.txt" | tr -d ' ') integration binaries over $LANES lane(s)."

# ---- 3. a database and a Redis index per lane -------------------------------

# Split a URL into <base>/<name> and its query string, so the lanes keep every
# connection option (sslmode and the like) the caller's URL carries.
DB_QUERY=""
case "$DATABASE_URL" in *\?*) DB_QUERY="?${DATABASE_URL#*\?}" ;; esac
DB_NOQ="${DATABASE_URL%%\?*}"
DB_BASE="${DB_NOQ%/*}"
DB_NAME="${DB_NOQ##*/}"
# The name goes into SQL (a lookup and a CREATE DATABASE); only plain names are
# accepted, so there is nothing to quote.
case "$DB_NAME" in
  '' | *[!A-Za-z0-9_]*) echo "::error::database name '$DB_NAME' in DATABASE_URL must be letters, digits and underscores to derive lane databases" >&2; exit 2 ;;
esac
REDIS_QUERY=""
case "$REDIS_URL" in *\?*) REDIS_QUERY="?${REDIS_URL#*\?}" ;; esac
REDIS_BASE=$(printf '%s' "${REDIS_URL%%\?*}" | sed 's|/[0-9][0-9]*$||; s|/$||')
MAX_CONN=$(psql "$DATABASE_URL" -tAc 'SHOW max_connections' | tr -d ' ')

# Pools open at once in one lane: the shared app's, and up to one direct app per
# test thread. The defaults come from the fixture itself, so a change to them
# changes this calculation too. An inherited DATABASE_MAX_CONNECTIONS sets the
# size of every pool. The lanes together must leave 10 server connections free.
FIXTURE=crates/kernel-test-common/src/lib.rs
SHARED_DEFAULT=$(sed -n 's/^const SHARED_POOL_SIZE: u32 = \([0-9]*\);.*/\1/p' "$FIXTURE")
DIRECT_DEFAULT=$(sed -n 's/^const DIRECT_POOL_SIZE: u32 = \([0-9]*\);.*/\1/p' "$FIXTURE")
if [ -z "$SHARED_DEFAULT" ] || [ -z "$DIRECT_DEFAULT" ]; then
  echo "::error::cannot read the pool defaults from $FIXTURE" >&2
  exit 1
fi
BUDGET=$((MAX_CONN - 10))
PER_LANE_POOLS=$((THREADS + 1))
if [ -n "${DATABASE_MAX_CONNECTIONS:-}" ]; then
  WORST=$((LANES * PER_LANE_POOLS * DATABASE_MAX_CONNECTIONS))
else
  WORST=$((LANES * (SHARED_DEFAULT + DIRECT_DEFAULT * THREADS)))
fi
POOL=""
if [ "$WORST" -gt "$BUDGET" ]; then
  POOL=$((BUDGET / (LANES * PER_LANE_POOLS)))
  if [ "$POOL" -lt 2 ]; then
    echo "::error::$LANES lane(s) of $THREADS threads cannot fit in $MAX_CONN server connections; use fewer lanes or threads" >&2
    exit 2
  fi
fi

lane_db_url() { # lane_db_url <k>
  if [ "$LANES" -eq 1 ]; then printf '%s' "$DATABASE_URL"; else printf '%s/%s_lane%s%s' "$DB_BASE" "$DB_NAME" "$1" "$DB_QUERY"; fi
}
lane_redis_url() {
  if [ "$LANES" -eq 1 ]; then printf '%s' "$REDIS_URL"; else printf '%s/%s%s' "$REDIS_BASE" "$1" "$REDIS_QUERY"; fi
}

k=1
while [ "$k" -le "$LANES" ] && [ "$LANES" -gt 1 ]; do
  name="${DB_NAME}_lane$k"
  have=$(psql "$DATABASE_URL" -tAc "SELECT 1 FROM pg_database WHERE datname = '$name'")
  if [ -z "$have" ]; then
    psql "$DATABASE_URL" -qc "CREATE DATABASE \"$name\"" > /dev/null
  fi
  k=$((k + 1))
done

# ---- 4. the lanes -----------------------------------------------------------

run_lane() { # run_lane <k>
  local k=$1 tgt dir exe rc t0
  local plan="$OUT/lane$k.plan"
  local started
  started=$(date +%s)
  : > "$OUT/lane$k.rc"
  {
    while read -r pkg tgt; do
      [ -z "$tgt" ] && continue
      dir=""
      exe=""
      while IFS=$'\t' read -r name d e; do
        if [ "$name" = "$tgt" ]; then dir=$d; exe=$e; break; fi
      done < "$OUT/binaries.txt"
      if [ -z "${exe:-}" ]; then
        echo "::error::no built binary for target $tgt" >&2
        echo "127 $tgt" >> "$OUT/lane$k.rc"
        continue
      fi
      echo "     Running $tgt ($exe)"
      t0=$(date +%s)
      rc=0
      (
        cd "$dir"
        # DATABASE_MAX_CONNECTIONS is left out of the environment when unset;
        # an empty value would be read as a value.
        if [ -n "$POOL" ]; then export DATABASE_MAX_CONNECTIONS="$POOL"; fi
        export CARGO_MANIFEST_DIR="$dir" RUSTC_BOOTSTRAP=1 RUST_TEST_THREADS="$THREADS"
        export DATABASE_URL="$(lane_db_url "$k")" REDIS_URL="$(lane_redis_url "$k")"
        exec "$exe" -Z unstable-options --report-time < /dev/null
      ) 2>&1 || rc=$?
      echo "$rc $tgt $(($(date +%s) - t0))" >> "$OUT/lane$k.rc"
    done < "$plan"
  } 2>&1 | MINE="$(cat "$plan")" awk -v targets="$OUT/lane$k.targets" -v tests="$OUT/lane$k.tests" \
    -f "$ROOT/scripts/ci-test-timings.awk" > "$OUT/lane$k.log" 2>&1 || true
  echo $(($(date +%s) - started)) > "$OUT/lane$k.wall"
}

run_units() {
  local t0 rc=0
  t0=$(date +%s)
  # Each command's status is kept on its own: a failing or missing nextest must
  # not be hidden by the doc tests that follow it.
  {
    echo "== unit tests (cargo nextest) =="
    cargo nextest run --workspace --lib --bins --no-fail-fast || rc=1
    echo "== doc tests =="
    cargo test --workspace --doc || rc=1
  } > "$OUT/units.log" 2>&1
  echo $rc > "$OUT/units.rc"
  echo $(($(date +%s) - t0)) > "$OUT/units.wall"
}

LANES_START=$(date +%s)
echo "== Running $LANES lane(s), $THREADS test threads per binary${POOL:+, DATABASE_MAX_CONNECTIONS=$POOL} =="
PIDS=""
k=1
while [ "$k" -le "$LANES" ]; do
  run_lane "$k" &
  PIDS="$PIDS $!"
  k=$((k + 1))
done
if [ "$UNITS" = alongside ]; then
  run_units &
  UNITS_PID=$!
fi
for p in $PIDS; do wait "$p" || true; done
LANES_END=$(date +%s)
if [ "$UNITS" = alongside ]; then wait "$UNITS_PID" || true; else run_units; fi
END=$(date +%s)

# ---- 6. summary -------------------------------------------------------------

FAILED=0
echo
echo "== Summary =="
k=1
while [ "$k" -le "$LANES" ]; do
  n=$(wc -l < "$OUT/lane$k.plan" | tr -d ' ')
  [ -e "$OUT/lane$k.rc" ] || : > "$OUT/lane$k.rc"
  bad=$(awk '$1 != 0 {c++} END {print c + 0}' "$OUT/lane$k.rc")
  # A lane that stopped early recorded fewer results than it planned: those
  # binaries did not run, which is a failure, not a pass.
  done_n=$(wc -l < "$OUT/lane$k.rc" | tr -d ' ')
  if [ "$done_n" -lt "$n" ]; then
    echo "  lane $k recorded $done_n of $n planned binaries"
    bad=$((bad + n - done_n))
  fi
  [ -s "$OUT/lane$k.wall" ] || echo 0 > "$OUT/lane$k.wall"
  echo "lane $k: $(cat "$OUT/lane$k.wall") s, $n binaries, $bad failed (database $(lane_db_url "$k" | sed 's|.*/||'))"
  if [ "$bad" -ne 0 ]; then
    FAILED=1
    awk '$1 != 0 {print "  FAILED binary: " $2 " (exit " $1 ")"}' "$OUT/lane$k.rc"
    grep -E '^test .* FAILED$|panicked at' "$OUT/lane$k.log" | head -20 | sed 's/^/    /' || true
    echo "  full output: $OUT/lane$k.log"
  fi
  k=$((k + 1))
done
echo "unit and doc tests: $(cat "$OUT/units.wall") s, $([ "$(cat "$OUT/units.rc")" = 0 ] && echo passed || echo FAILED) ($OUT/units.log)"
[ "$(cat "$OUT/units.rc")" = 0 ] || FAILED=1
echo "10 slowest binaries:"
cat "$OUT"/lane*.rc | sort -k3,3nr | head -10 | awk '{printf "  %5s s  %s\n", $3, $2}'
# Keep this run's per target times for the next run's partition.
{ grep '^@' "$ROOT/.config/ci-test-weights.txt"; cat "$OUT"/lane*.targets; } > "$HISTORY.new" 2> /dev/null \
  && mv "$HISTORY.new" "$HISTORY" || true
echo "build $((BUILT - START)) s, lanes $((LANES_END - LANES_START)) s, total $((END - START)) s"
if [ "$FAILED" -ne 0 ]; then
  echo "FAILED"
  exit 1
fi
echo "PASSED"
