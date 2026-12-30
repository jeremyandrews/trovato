#!/usr/bin/env bash
#
# Tests scripts/ci-flake-hunt.sh without a database, Redis or cargo: a copy
# of the script beside a stand-in scripts/ci-test-shard.sh, a stand-in psql
# that logs what it is asked, and a stand-in Redis (python3) that logs each
# command it receives. Checks what the hunt touches outside its own runs:
# which database it creates and drops, what it sends to Redis, which logs it
# counts, and that a table it cannot write fails it.
#
#   ./scripts/ci-flake-hunt-test.sh
#
# Runs in CI's Test job and in scripts/pre-commit-check.sh, in a few seconds.
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
command -v python3 > /dev/null || { echo "python3 is needed for the stand-in Redis" >&2; exit 2; }
T=$(mktemp -d)
REDIS_PID=""
trap '[ -n "$REDIS_PID" ] && kill "$REDIS_PID" 2> /dev/null; rm -rf "$T"' EXIT
FAILS=0
pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }
check() { if eval "$2"; then pass "$1"; else fail "$1"; fi; }

# The hunt, copied beside a stand-in shard script that passes, or fails one
# test when FAKE_FAIL is set.
mkdir -p "$T/root/scripts" "$T/bin"
cp "$ROOT/scripts/ci-flake-hunt.sh" "$T/root/scripts/"
cat > "$T/root/scripts/ci-test-shard.sh" << 'EOF'
#!/usr/bin/env bash
echo "::group::run this shard's targets"
echo "     Running tests/alpha_test.rs (target/debug/deps/alpha_test)"
if [ -n "${FAKE_FAIL:-}" ]; then
  echo "test it_works ... FAILED"
  echo "---- it_works stdout ----"
  echo "thread 'it_works' panicked at tests/alpha_test.rs:1:1:"
  echo "the made up failure"
  # FAKE_FAIL=purpose: the panic above was made on purpose and caught, and
  # what follows is migrated_db_test's own output of run 52506094964, cut.
  if [ "$FAKE_FAIL" = purpose ]; then
    echo "stack backtrace:"
    echo "   1: core::panicking::panic_fmt"
    echo ""
    echo "thread 'it_works' (100627) panicked at tests/alpha_test.rs:132:18:"
    echo "called \`Result::unwrap()\` on an \`Err\` value: 42501, a|b \$(touch $0.ran)"
    echo "note: run with RUST_BACKTRACE=1"
    echo ""
    echo "thread 'it_works' (100627) panicked at tests/alpha_test.rs:1:1:"
    echo "the made up failure"
    echo ""
    echo "thread 'it_works' (100627) panicked at tests/alpha_test.rs:150:5:"
    echo "assertion \`left == right\` failed"
    echo "  left: None"
  fi
  # FAKE_FAIL=tab: what separates the parser's columns and a row's messages.
  if [ "$FAKE_FAIL" = tab ]; then
    printf 'thread %s panicked at tests/alpha_test.rs:2:2:\none\ttab and <br> here\n' "'it_works'"
    printf 'thread %s panicked at tests/alpha_test.rs:3:3:\nthe refusal\n' "'it_works'"
  fi
  echo "failures:"
  echo "test result: FAILED. 0 passed; 1 failed"
  echo "::endgroup::"
  exit 1
fi
# FAKE_ERR: a test that returns an error prints no panic.
if [ -n "${FAKE_ERR:-}" ]; then
  echo "test it_works - should panic ... FAILED <0.1s>"
  echo "---- it_works stdout ----"
  echo "Error: the first line"
  echo "a second line"
  echo "failures:"
  echo "test result: FAILED. 0 passed; 1 failed"
  echo "::endgroup::"
  exit 1
fi
echo "test it_works ... ok"
echo "test result: ok. 1 passed; 0 failed"
echo "::endgroup::"
EOF
# psql: logs each -c statement; CREATE fails when FAKE_EXISTS is set, or from
# the second one on with FAKE_EXISTS=later.
cat > "$T/bin/psql" << 'EOF'
#!/usr/bin/env bash
while [ $# -gt 0 ]; do
  if [ "$1" = "-c" ]; then
    echo "$2" >> "$FAKE_PSQL_LOG"
    case "$2" in CREATE*) [ -z "${FAKE_EXISTS:-}" ] || { [ "$FAKE_EXISTS" = later ] && [ "$(grep -c ^CREATE "$FAKE_PSQL_LOG")" = 1 ]; } || { echo "ERROR: database exists" >&2; exit 1; } ;; esac
    shift
  fi
  shift
done
EOF
chmod +x "$T/root/scripts/"*.sh "$T/bin/psql"

# The stand-in Redis: logs every command; answers -ERR to SELECT 99, +OK to
# everything else.
cat > "$T/redis.py" << 'EOF'
import socket, sys
log, portfile = sys.argv[1], sys.argv[2]
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 0)); s.listen(8)
open(portfile, "w").write(str(s.getsockname()[1]))
while True:
    c, _ = s.accept()
    f = c.makefile("rb")
    for line in f:
        cmd = line.decode().strip()
        if not cmd:
            continue
        open(log, "a").write(cmd + "\n")
        c.sendall(b"-ERR DB index is out of range\r\n" if cmd == "SELECT 99" else b"+OK\r\n")
    c.close()
EOF
python3 -I "$T/redis.py" "$T/redis.log" "$T/redis.port" &
REDIS_PID=$!
disown "$REDIS_PID" 2> /dev/null || true
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do [ -s "$T/redis.port" ] && break; sleep 0.1; done
[ -s "$T/redis.port" ] || { echo "the stand-in Redis did not start" >&2; exit 2; }
RPORT=$(cat "$T/redis.port")

# hunt <name> [VAR=value]... -- <arguments>: runs the copy, output in $T/<name>.out.
hunt() {
  local name=$1; shift
  local envs=()
  while [ "$1" != "--" ]; do envs+=("$1"); shift; done
  shift
  : > "$T/psql.log"; : > "$T/redis.log"
  env PATH="$T/bin:$PATH" FAKE_PSQL_LOG="$T/psql.log" DATABASE_URL="postgres://u@localhost/trovato_test" \
    REDIS_URL="redis://127.0.0.1:$RPORT/3" ${envs[@]+"${envs[@]}"} \
    "$T/root/scripts/ci-flake-hunt.sh" "$@" > "$T/$name.out" 2>&1
}

# A clean hunt: creates its own database before dropping anything, empties
# Redis database 3 with SELECT answered first, drops the database at the end.
hunt clean -- --runs 2 --shard 1
rc=$?
check "clean hunt exits 0" '[ "$rc" -eq 0 ]'
check "and reports no failure" 'grep -q "No test failed" "$T/clean.out"'
check "its first statement is a CREATE, never a DROP" 'head -1 "$T/psql.log" | grep -q "^CREATE DATABASE \"trovato_test_hunt_[0-9][0-9]*\"$"'
check "its last statement drops that same database" '[ "$(tail -1 "$T/psql.log" | sed "s/DROP DATABASE IF EXISTS //; s/ WITH (FORCE)//")" = "$(head -1 "$T/psql.log" | sed "s/CREATE DATABASE //")" ]'
check "it selects Redis database 3, then flushes it, once per run" '[ "$(tr "\n" " " < "$T/redis.log")" = "SELECT 3 FLUSHDB SELECT 3 FLUSHDB " ]'
first=$(head -1 "$T/psql.log")
hunt again -- --runs 1 --shard 1
check "a second hunt uses a database of its own" '[ "$(head -1 "$T/psql.log")" != "$first" ]'

# A database by that name exists: the hunt fails and drops nothing.
hunt exists FAKE_EXISTS=1 -- --runs 1 --shard 1
rc=$?
check "a hunt whose database exists fails" '[ "$rc" -ne 0 ]'
check "and drops no database" '! grep -q DROP "$T/psql.log"'

# Redis refuses the SELECT: nothing is flushed.
hunt badselect REDIS_URL="redis://127.0.0.1:$RPORT/99" -- --runs 1 --shard 1
rc=$?
check "a refused SELECT fails the hunt" '[ "$rc" -ne 0 ]'
check "and no FLUSHDB reaches Redis" '! grep -q FLUSHDB "$T/redis.log"'
hunt v6 REDIS_URL="redis://[::1]:$RPORT/3" -- --runs 1 --shard 1
rc=$?
check "an IPv6 Redis URL is refused" '[ "$rc" -ne 0 ] && [ ! -s "$T/redis.log" ]'
hunt pct REDIS_URL="redis://:p%40ss@127.0.0.1:$RPORT/3" -- --runs 1 --shard 1
rc=$?
check "percent encoded Redis credentials are refused" '[ "$rc" -ne 0 ] && [ ! -s "$T/redis.log" ]'

# A failing test is counted.
hunt failing FAKE_FAIL=1 -- --runs 1 --shard 1
rc=$?
check "a failing test exits 1" '[ "$rc" -eq 1 ]'
check "and is a row with its message" 'grep -q "| alpha_test it_works | 1 of 1 | 1 | 1 | the made up failure |" "$T/failing.out"'

# A test that panics on purpose first: every distinct message, in order, once.
hunt purpose FAKE_FAIL=purpose -- --runs 2 --shard 1
# shellcheck disable=SC2016 # the text as the test printed it
row='| alpha_test it_works | 2 of 2 | 2 | 2 | the made up failure<br>called `Result::unwrap()` on an `Err` value: 42501, a\|b $(touch '
check "a panic made on purpose does not hide the failure" 'grep -qF "$row" "$T/purpose.out"'
check "a message is shown once, and the last one too" 'grep -q "ran)<br>assertion .left == right. failed |$" "$T/purpose.out"'
check "and no message is run" '[ -z "$(find "$T" -name "*.ran")" ]'
hunt tab FAKE_FAIL=tab -- --runs 1 --shard 1
check "a tab and a <br> in a message hide nothing after it" 'grep -qF "| 1 of 1 | 1 | 1 | the made up failure<br>one tab and &lt;br> here<br>the refusal |" "$T/tab.out"'
check "and add no row" '[ "$(grep -c "^| [a-z(]" "$T/tab.out")" = 1 ]'
hunt err FAKE_ERR=1 -- --runs 1 --shard 1
check "without a panic the row shows the first line" 'grep -q "| alpha_test it_works | 1 of 1 | 1 | 1 | Error: the first line |" "$T/err.out"'

# A hunt that stops in its second run leaves what the first one found.
hunt cut FAKE_FAIL=1 FAKE_EXISTS=later -- --runs 2 --shard 1 --out "$T/cut.md"
rc=$?
check "a hunt that cannot start its second run fails" '[ "$rc" -eq 1 ]'
check "its table has the first run's failure" 'grep -q "| alpha_test it_works | 1 of 2 | 1 | 1 | the made up failure |" "$T/cut.md"'
check "and says how far it came" 'grep -qx "The hunt did not finish: 2 of 4 passes ran." "$T/cut.md"'
check "which a finished hunt does not" '! grep -q "did not finish" "$T/failing.out" "$T/clean.out"'

# A --keep directory holding an earlier hunt's failing run 2: not counted.
mkdir -p "$T/keep"
hunt keep1 FAKE_FAIL=1 -- --runs 2 --shard 1 --keep "$T/keep"
check "a kept failing hunt leaves its logs" '[ -s "$T/keep/run2-shard1-pass1.log" ]'
hunt keep2 -- --runs 1 --shard 1 --keep "$T/keep"
rc=$?
check "a clean hunt in that directory exits 0" '[ "$rc" -eq 0 ]'
check "and counts none of the earlier logs" 'grep -q "No test failed" "$T/keep2.out"'

# A table that cannot be written fails the hunt, before any run.
: > "$T/notadir"
hunt out -- --runs 1 --shard 1 --out "$T/notadir/table.md"
rc=$?
check "an unwritable --out fails" '[ "$rc" -eq 2 ]'
check "before any run" '! grep -q "run 1/1" "$T/out.out"'

echo
if [ "$FAILS" -gt 0 ]; then
  echo "$FAILS check(s) failed"
  exit 1
fi
echo "every check passed"
