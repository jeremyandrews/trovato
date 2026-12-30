#!/usr/bin/env bash
#
# The flake hunt: run the integration targets N times the way a CI Test shard
# runs them, never stopping at a failure, and count how often each test
# failed.
#
#   ./scripts/ci-flake-hunt.sh --runs N [--shard K] [--filter <target>]... [--out FILE]
#
#   --runs N         how many times (required, 1 or more)
#   --shard K        only shard K of CI's four (default: every shard, one
#                    after another)
#   --filter T       only the integration target T (repeat for more); the
#                    shards that do not hold it are skipped
#   --out FILE       also write the table to FILE (Markdown)
#   --keep DIR       keep each pass's full output under DIR (default: a
#                    temporary directory, removed at the end)
#
# One run of a shard is what CI's Test job does: scripts/ci-test-shard.sh
# with the same partition, the same bundle and RUST_TEST_THREADS=4, twice
# against one database, which starts empty. Each run of each shard gets a
# database of its own beside the one DATABASE_URL names, `<name>_hunt_<pid>`,
# which this hunt creates (it fails rather than touch one that exists),
# drops and creates again, so no run inherits another's rows and two hunts
# never share one; it is dropped at the end, also when the hunt is
# interrupted. The Redis database REDIS_URL names is emptied before each run,
# as a CI job starts with its own Redis.
#
# It prints, and writes to FILE, a table of every test that failed at least
# once: the runs it failed in out of N, the passes it failed in, and the
# first line of each distinct failure message, of every panic in the test's
# output: a test that panics on purpose first shows that and what failed it.
# A target whose process died
# without reporting (a stack overflow, a signal) is a row of its own,
# `<target> (process)`. The exit code is 1 when any test failed, 0 when none
# did, 2 on a usage error. The table is written after every pass and says how
# many have run until all have, so a hunt cut short leaves what it found.
#
# Needs: what scripts/ci-test-shard.sh needs (cargo, jq, PostgreSQL and Redis
# at DATABASE_URL and REDIS_URL, the WASM plugins built once with
# scripts/ci-build-plugins.sh, MinIO for the S3 tests under CI), and psql.
# Bash 3.2 safe. docs/testing-ci.md, "The flake hunt", says how to run it
# locally and in CI.
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
RUNS=""
SHARDS=""
FILTER=""
OUT=""
KEEP=""
TOTAL_SHARDS="${TOTAL_SHARDS:-4}"
usage() { sed -n 2,37p "$0" | sed 's/^# \{0,1\}//'; }
while [ $# -gt 0 ]; do
  case "$1" in
    --runs) RUNS="${2:-}"; shift 2 || { usage >&2; exit 2; } ;;
    --shard) SHARDS="${2:-}"; shift 2 || { usage >&2; exit 2; } ;;
    --filter) FILTER="$FILTER ${2:-}"; shift 2 || { usage >&2; exit 2; } ;;
    --out) OUT="${2:-}"; shift 2 || { usage >&2; exit 2; } ;;
    --keep) KEEP="${2:-}"; shift 2 || { usage >&2; exit 2; } ;;
    -h | --help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done
case "$RUNS" in '' | *[!0-9]* | 0) echo "--runs must be a positive number" >&2; exit 2 ;; esac
if [ -n "$SHARDS" ]; then
  case "$SHARDS" in *[!0-9]* | 0) echo "--shard must be a number from 1 to $TOTAL_SHARDS" >&2; exit 2 ;; esac
  [ "$SHARDS" -le "$TOTAL_SHARDS" ] || { echo "--shard must be a number from 1 to $TOTAL_SHARDS" >&2; exit 2; }
else
  SHARDS=$(seq 1 "$TOTAL_SHARDS" | tr '\n' ' ')
fi
FILTER="${FILTER# }"
: "${DATABASE_URL:?DATABASE_URL must be set}"
: "${REDIS_URL:?REDIS_URL must be set}"
command -v psql > /dev/null || { echo "psql is needed to give each run a fresh database" >&2; exit 2; }
# A table that cannot be written is found out now, not after the runs.
if [ -n "$OUT" ]; then
  { mkdir -p "$(dirname "$OUT")" && : >> "$OUT"; } 2> /dev/null || { echo "cannot write --out $OUT" >&2; exit 2; }
fi

# CLEANUP runs at exit: the temporary directory, and the hunt's database.
CLEANUP=""
trap 'eval "$CLEANUP"' EXIT
trap 'exit 130' INT TERM
if [ -n "$KEEP" ]; then
  WORK="$KEEP"; mkdir -p "$WORK" || exit 2
else
  WORK=$(mktemp -d) || exit 2
  # Expanded when the trap runs, not now.
  # shellcheck disable=SC2016
  CLEANUP='rm -rf "$WORK";'
fi

# The hunt's database, beside the caller's, so the caller's is left alone.
DB_QUERY=""
case "$DATABASE_URL" in *\?*) DB_QUERY="?${DATABASE_URL#*\?}" ;; esac
DB_NOQ="${DATABASE_URL%%\?*}"
DB_BASE="${DB_NOQ%/*}"
DB_NAME="${DB_NOQ##*/}"
case "$DB_NAME" in
  '' | *[!A-Za-z0-9_]*) echo "database name '$DB_NAME' in DATABASE_URL must be letters, digits and underscores" >&2; exit 2 ;;
esac
HUNT_DB="${DB_NAME}_hunt_$$"
HUNT_URL="$DB_BASE/$HUNT_DB$DB_QUERY"
# Quiet: `DROP ... IF EXISTS` of a database that is not there is a NOTICE.
# Only psql's own session; the tests keep the environment they were given.
pg() { PGOPTIONS="${PGOPTIONS:-} -c client_min_messages=warning" psql "$@"; }
# flush_redis: FLUSHDB on the database REDIS_URL names, so a run starts with
# an empty Redis, as a CI job's own service does. Over bash's /dev/tcp, so the
# hunt needs no redis-cli: `redis://[[user]:password@]host[:port][/db]`, a
# host name or IPv4 address and credentials as written, not percent encoded;
# anything else is refused before connecting. Each reply is read before the
# next command is sent, so a refused AUTH or SELECT flushes nothing.
flush_redis() {
  local u=${REDIS_URL#redis://} auth="" hp db=0 host port reply
  case "$REDIS_URL" in redis://*) ;; *) echo "REDIS_URL must start with redis://" >&2; return 1 ;; esac
  case "$u" in *@*) auth=${u%%@*}; u=${u#*@} ;; esac
  hp=${u%%/*}
  case "$u" in */*) db=${u#*/}; db=${db%%\?*}; [ -n "$db" ] || db=0 ;; esac
  host=${hp%%:*}; port=6379
  case "$hp" in *:*) port=${hp##*:} ;; esac
  case "$host$port$db" in '' | *[!A-Za-z0-9.-]*) echo "REDIS_URL: the hunt takes a host name or IPv4 address, a port and a database number" >&2; return 1 ;; esac
  case "$port$db" in *[!0-9]*) echo "REDIS_URL: the port and database must be numbers" >&2; return 1 ;; esac
  case "$auth" in *%*) echo "REDIS_URL: percent encoded credentials are not decoded by the hunt" >&2; return 1 ;; esac
  exec 9<> "/dev/tcp/$host/$port" || return 1
  if [ -n "$auth" ]; then
    case "$auth" in :*) printf 'AUTH %s\r\n' "${auth#:}" >&9 ;; *:*) printf 'AUTH %s %s\r\n' "${auth%%:*}" "${auth#*:}" >&9 ;; *) printf 'AUTH %s\r\n' "$auth" >&9 ;; esac
    read -r reply <&9; case "$reply" in +OK*) ;; *) exec 9<&-; return 1 ;; esac
  fi
  printf 'SELECT %s\r\n' "$db" >&9
  read -r reply <&9; case "$reply" in +OK*) ;; *) exec 9<&-; return 1 ;; esac
  printf 'FLUSHDB\r\n' >&9
  read -r reply <&9; exec 9<&-
  case "$reply" in +OK*) return 0 ;; *) return 1 ;; esac
}
# The hunt drops only the database it created: the first CREATE fails on a
# name that exists, and nothing is dropped before it succeeded.
# Only the role that logged in may end the sessions a killed test left open, and
# DATABASE_URL's role acts as another, the databases' owner: SET ROLE NONE.
# WITH (FORCE) is refused while autovacuum is at work in the database, because its
# worker is no session of the role's. A drop without it ends the worker by itself.
CREATED=""
force_drop() {
  pg "$DATABASE_URL" -qX -v ON_ERROR_STOP=1 -c "SET ROLE NONE" -c "DROP DATABASE IF EXISTS \"$HUNT_DB\" WITH (FORCE)" > /dev/null 2>&1 ||
    pg "$DATABASE_URL" -qX -v ON_ERROR_STOP=1 -c "SET ROLE NONE" \
      -c "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '$HUNT_DB' AND usename = session_user" \
      -c "DROP DATABASE IF EXISTS \"$HUNT_DB\"" > /dev/null
}
drop_db() {
  [ -n "$CREATED" ] || return 0
  force_drop 2> /dev/null && CREATED=""
}
fresh_db() {
  if [ -n "$CREATED" ]; then
    force_drop || return 1
    CREATED=""
  fi
  pg "$DATABASE_URL" -qX -v ON_ERROR_STOP=1 -c "CREATE DATABASE \"$HUNT_DB\"" > /dev/null || return 1
  CREATED=1
}
CLEANUP="$CLEANUP drop_db;"

# Which shards to run: with --filter, those that hold one of the targets,
# asked of the partition itself (PLAN_FILE), not a copy of it.
PLAN_SHARDS=""
for k in $SHARDS; do
  if [ -n "$FILTER" ]; then
    PLAN_FILE="$WORK/plan$k" SHARD=$k TOTAL_SHARDS=$TOTAL_SHARDS "$ROOT/scripts/ci-test-shard.sh" > "$WORK/plan$k.log" 2>&1 \
      || { cat "$WORK/plan$k.log" >&2; exit 1; }
    hit=$(awk -v f=" $FILTER " 'index(f, " " $2 " ")' "$WORK/plan$k")
    [ -n "$hit" ] || continue
  fi
  PLAN_SHARDS="$PLAN_SHARDS $k"
done
if [ -z "$PLAN_SHARDS" ]; then
  echo "no shard of $TOTAL_SHARDS holds a target named in --filter ($FILTER)" >&2
  exit 2
fi
if [ -n "$FILTER" ]; then
  for t in $FILTER; do
    found=""
    for k in $SHARDS; do grep -q " $t\$" "$WORK/plan$k" 2> /dev/null && found=1; done
    [ -n "$found" ] || { echo "--filter $t names no integration target" >&2; exit 2; }
  done
fi

# The parser: libtest's output, as relabelled by scripts/ci-test-shard.sh.
# `<target> <test>` failures from `test <name> ... FAILED` lines, their
# messages from the `---- <name> stdout ----` blocks (the line after each
# `thread ... panicked at`, every distinct one in order, with `<br>` between
# them; else the first line of the block), and a target that began
# (`Running tests/<target>.rs`) but printed no `test result:` as a process
# failure, with the last line it printed. A compile failure is a row too.
# Every panic, because no rule finds the one that matters: a test may catch a
# panic it made itself, so the first is not the failure, and a cleanup that
# fails changes the assertion after it, so the last names only the outcome
# (migrated_db_test, run 52506094964: on purpose, the refusal, the assertion).
# A tab a test printed becomes a space and its `<br>` `&lt;br>`, as both have a
# meaning here.
# Each pass is parsed as it ends (parse_pass <run> <shard> <pass> <exit>), so a
# hunt that stops early has reported what the passes before it found.
parse_pass() {
  local i=$1 k=$2 p=$3 rc=$4 line
  local f="$WORK/run$i-shard$k-pass$p.log"
  awk -v run="$i" -v pass="$p" -v shard="$k" '
    function flush_target() {
      if (cur != "" && !done) {
        key = cur " (process)"
        msg[key] = (last != "" ? last : "the process ended without a test result")
        printf "%s\t%s\t%s\t%s\t%s\n", key, run, pass, msg[key], shard
      }
    }
    { gsub(/\033\[[0-9;]*m/, ""); gsub(/\t/, " "); gsub(/<br>/, "\\&lt;br>") }
    /^ *Running / {
      flush_target()
      cur = $0; sub(/^ *Running /, "", cur); sub(/ .*$/, "", cur); sub(/^tests\//, "", cur); sub(/\.rs$/, "", cur)
      done = 0; last = ""; next
    }
    /^test result:/ { done = 1 }
    # After the run group (df, the script errors) the output is no target.
    /^::endgroup::/ { flush_target(); cur = ""; next }
    /^test .* \.\.\. FAILED/ {
      t = $0; sub(/^test /, "", t); sub(/ \.\.\. FAILED.*$/, "", t); sub(/ - should panic$/, "", t)
      order[++nf] = cur " " t
    }
    /^---- .* stdout ----$/ {
      inblk = $0; sub(/^---- /, "", inblk); sub(/ stdout ----$/, "", inblk)
      # The bundle relabels `test` lines only; a block keeps the module prefix.
      if (index(inblk, cur "::") == 1) inblk = substr(inblk, length(cur) + 3)
      inblk = cur " " inblk; want = 1; next
    }
    inblk != "" && /^thread .* panicked at / { want = 2; next }
    inblk != "" && want && /[^ \t]/ {
      if (want == 2) {
        if (!((inblk SUBSEP $0) in said)) { said[inblk SUBSEP $0] = 1; m[inblk] = m[inblk] (m[inblk] == "" ? "" : "<br>") $0 }
        want = 0
      } else if (!(inblk in first) && $0 !~ /^(running|test |failures:)/) first[inblk] = $0
    }
    /^failures:$/ { inblk = "" }
    /^error: (could not compile|test failed)/ && cur == "" {
      printf "%s\t%s\t%s\t%s\t%s\n", "(build)", run, pass, $0, shard
    }
    /[^ \t]/ && !/^test / && !/^ *Running / { last = $0 }
    END {
      flush_target()
      for (i = 1; i <= nf; i++) {
        k = order[i]
        printf "%s\t%s\t%s\t%s\t%s\n", k, run, pass, ((k in m) ? m[k] : (k in first) ? first[k] : "(no message printed)"), shard
      }
    }' "$f" >> "$WORK/failures.tsv"
  # A pass that failed with no test or target to show for it (the timings
  # parser refusing the output, a build error) is a row too, so a failure is
  # never silent.
  if [ "$rc" -ne 0 ] && ! awk -F '\t' -v r="$i" -v p="$p" -v k="$k" '$2 == r && $3 == p && $5 == k { f = 1 } END { exit !f }' "$WORK/failures.tsv"; then
    line=$(grep -E '::error::|^error' "$f" | head -1 | tr '\t' ' ')
    printf '%s\t%s\t%s\t%s\t%s\n' "(shard $k pass)" "$i" "$p" "${line:-exit code non-zero, no failing test named}" "$k" >> "$WORK/failures.tsv"
  fi
}

# The table of the passes so far. It says so until the last one is done, and
# flake-gate-issues reads that line (crates/ci-tools).
TABLE="$WORK/table.md"
PASSES=$((RUNS * $(echo "$PLAN_SHARDS" | wc -w) * 2))
write_table() {
  local ran
  ran=$(grep -c . "$WORK/passes")
  {
    echo "### Flake hunt"
    echo
    echo "$RUNS run(s) of shard(s)$PLAN_SHARDS${FILTER:+, targets $FILTER}, two passes each on one database, as CI runs them; $(( ($(date +%s) - STARTED) / 60 )) minutes, $(git -C "$ROOT" rev-parse --short HEAD 2> /dev/null || echo unknown)."
    echo
    if [ "$ran" -lt "$PASSES" ]; then
      echo "The hunt did not finish: $ran of $PASSES passes ran."
      echo
    fi
    if [ ! -s "$WORK/failures.tsv" ]; then
      echo "No test failed."
    else
      echo "| Test | Failed runs | Pass 1 | Pass 2 | First line of each distinct failure |"
      echo "| --- | --- | --- | --- | --- |"
      sort -t "$(printf '\t')" -k1,1 -k2,2n "$WORK/failures.tsv" | awk -F '\t' -v n="$RUNS" '
        function esc(s) { gsub(/\|/, "\\|", s); if (length(s) > 200) s = substr(s, 1, 200) "..."; return s }
        {
          k = $1
          if (!(k in seen)) { seen[k] = 1; keys[++nk] = k }
          if (!((k SUBSEP $2) in runs)) { runs[k SUBSEP $2] = 1; nr[k]++ }
          np[k SUBSEP $3]++
          nm = split($4, part, "<br>")
          for (j = 1; j <= nm; j++)
            if (!((k SUBSEP part[j]) in msgs)) { msgs[k SUBSEP part[j]] = 1; ml[k] = ml[k] (ml[k] == "" ? "" : "<br>") esc(part[j]) }
        }
        END {
          for (i = 1; i <= nk; i++) { k = keys[i]; printf "%d\t| %s | %d of %d | %d | %d | %s |\n", nr[k], esc(k), nr[k], n, np[k SUBSEP 1], np[k SUBSEP 2], ml[k] }
        }' | sort -t "$(printf '\t')" -k1,1rn -k2,2 | cut -f 2-
    fi
  } > "$TABLE"
}
echo "flake hunt: $RUNS run(s) of shard(s)$PLAN_SHARDS${FILTER:+, targets $FILTER}, database $HUNT_DB"
STARTED=$(date +%s)
# One `<run> <shard> <pass> <exit>` line per pass, for the totals.
: > "$WORK/passes"
: > "$WORK/failures.tsv"
# After every pass, for a hunt that a time limit or a server ends.
write_out() { write_table && { [ -z "$OUT" ] || cp "$TABLE" "$OUT"; }; }
write_out
i=1
while [ "$i" -le "$RUNS" ]; do
  for k in $PLAN_SHARDS; do
    if ! fresh_db; then
      echo "::error::could not create the hunt database $HUNT_DB" >&2
      exit 1
    fi
    if ! flush_redis; then
      echo "::error::could not empty the Redis database REDIS_URL names" >&2
      exit 1
    fi
    for p in 1 2; do
      log="$WORK/run$i-shard$k-pass$p.log"
      t0=$(date +%s)
      # Each pass as CI runs it; the shard script's own exit says whether a
      # target failed. Its output is kept whole for the parser below.
      env DATABASE_URL="$HUNT_URL" SHARD="$k" TOTAL_SHARDS="$TOTAL_SHARDS" ${FILTER:+ONLY="$FILTER"} \
        RUST_TEST_THREADS=4 "$ROOT/scripts/ci-test-shard.sh" > "$log" 2>&1 < /dev/null
      rc=$?
      echo "$i $k $p $rc" >> "$WORK/passes"
      echo "  run $i/$RUNS, shard $k, pass $p: $([ "$rc" -eq 0 ] && echo ok || echo FAILED) in $(($(date +%s) - t0)) s"
      parse_pass "$i" "$k" "$p" "$rc"
      write_out
    done
  done
  i=$((i + 1))
done
drop_db

echo
cat "$TABLE"
if [ -n "$OUT" ]; then
  if ! cp "$TABLE" "$OUT"; then
    echo "::error::could not write the table to $OUT" >&2
    exit 2
  fi
  echo
  echo "written to $OUT"
fi
[ -s "$WORK/failures.tsv" ] && exit 1
exit 0
