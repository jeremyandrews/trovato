#!/usr/bin/env bash
#
# Tests for scripts/ci-lean-install.sh, against fake curl, elan and timeout
# commands that print what the real ones do, and for how lean.yml calls it.
# Needs nothing but bash and pauses for no time.
#
#   1. a download that fails twice is tried again, and one that keeps failing
#      stops after three tries and is named;
#   2. a failure to install is not tried again, nor called a download failure;
#   3. each job of lean.yml installs through the script, builds, and runs
#      its differential test (the lean job the axiom check too), all
#      bare, so a failed proof fails on its first try.
#
#   ./scripts/ci-lean-install-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
FAILS=0

pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }
# same <name> <want> <got>
same() { if [ "$2" = "$3" ]; then pass "$1"; else fail "$1: want [$2] got [$3]"; fi; }
# says <name> <text>: the last run printed the text
says() { if grep -qF -- "$2" "$WORK/out"; then pass "$1"; else fail "$1: no [$2] in: $(cat "$WORK/out")"; fi; }
# silent <name> <text>: the last run did not print it
silent() { if grep -qF -- "$2" "$WORK/out"; then fail "$1: [$2] in: $(cat "$WORK/out")"; else pass "$1"; fi; }

mkdir "$WORK/bin"
cat >"$WORK/bin/timeout" <<'SH'
#!/usr/bin/env bash
shift
exec "$@"
SH
# curl writes the installer script; the script and elan are the same fake, which
# counts its calls and fails with $FAKE_SAYS (exit $FAKE_EXIT) until call
# $FAKE_GOOD; 0 never succeeds.
cat >"$WORK/bin/curl" <<'SH'
#!/usr/bin/env bash
echo "$*" >>"$FAKE/curl.args"
[ -z "${FAKE_CURL_DEAD:-}" ] || { echo "curl: (22) The requested URL returned error: 503" >&2; exit 22; }
while [ "$1" != "-o" ]; do shift; done
cp "$FAKE/bin/elan" "$2"
SH
cat >"$WORK/bin/elan" <<'SH'
#!/bin/sh
echo "$*" >>"$FAKE/calls"
n=$(wc -l <"$FAKE/calls")
if [ "$FAKE_GOOD" -ne 0 ] && [ "$n" -ge "$FAKE_GOOD" ]; then echo "installed"; exit 0; fi
printf '%s\n' "$FAKE_SAYS" >&2
exit "$FAKE_EXIT"
SH
chmod +x "$WORK"/bin/*

# run <elan|toolchain> <good call> <exit> <what it prints>
run() {
    rm -f "$WORK/calls" "$WORK/curl.args" "$WORK/path"
    touch "$WORK/calls" "$WORK/path"
    STATUS=0
    env PATH="$WORK/bin:$PATH" FAKE="$WORK" FAKE_GOOD="$2" FAKE_EXIT="$3" FAKE_SAYS="$4" RETRY_PAUSE=0 \
        ELAN_VERSION=v0.0.0 RUNNER_TEMP="$WORK" GITHUB_PATH="$WORK/path" HOME="$WORK/home" \
        bash "$ROOT/scripts/ci-lean-install.sh" "$1" >"$WORK/out" 2>&1 || STATUS=$?
    CALLS=$(($(wc -l <"$WORK/calls")))
}

BINARY_503="curl: (22) The requested URL returned error: 503
elan: command failed: curl -sSfL https://github.com/leanprover/elan/releases/latest/download/elan-x86_64-unknown-linux-gnu.tar.gz"
BINARY_DISK="curl: (23) Failure writing output to destination
elan: command failed: curl -sSfL https://github.com/leanprover/elan/releases/latest/download/elan-x86_64-unknown-linux-gnu.tar.gz"
BINARY_LOCAL="error: could not create bin directory: '/h/.elan/bin'"
TOOLCHAIN_503="error: could not download file from 'https://releases.lean-lang.org/lean4/v0/lean.tar.zst' to '/h/.elan/tmp/x_file'
info: caused by: error during download"
TOOLCHAIN_DISK="error: could not download file from 'https://releases.lean-lang.org/lean4/v0/lean.tar.zst' to '/h/.elan/tmp/x_file'
info: caused by: unable to write download to disk"
# elan's own update check may fail as well, and says nothing about the install.
TOOLCHAIN_LOCAL="warning: could not check for elan self-update: error during download
error: could not create toolchains directory: '/h/.elan/toolchains'"

# 1. Downloads.
export FAKE_CURL_DEAD=1
run elan 1 1 ""
unset FAKE_CURL_DEAD
same "dead installer script: fails" 1 "$STATUS"
says "dead installer script: is named" "::error::could not download the elan installer script, https://raw.githubusercontent.com/leanprover/elan/v0.0.0/elan-init.sh"
same "dead installer script: nothing is run" 0 "$CALLS"

run elan 3 1 "$BINARY_503"
same "elan binary fails twice: succeeds" 0 "$STATUS"
same "elan binary fails twice: three tries" 3 "$CALLS"
same "elan binary fails twice: elan is put on the path" "$WORK/home/.elan/bin" "$(cat "$WORK/path")"
if grep -q -- '--retry 2 --retry-all-errors .*--max-time ' "$WORK/curl.args"; then
    pass "the installer script is fetched with curl's retry"
else
    fail "the installer script is fetched with curl's retry: $(cat "$WORK/curl.args")"
fi

run elan 0 1 "$BINARY_503"
same "elan binary keeps failing: fails" 1 "$STATUS"
same "elan binary keeps failing: three tries" 3 "$CALLS"
says "elan binary keeps failing: is named" "::error::could not download the elan binary (elan-init.sh)"

run toolchain 3 1 "$TOOLCHAIN_503"
same "toolchain fails twice: succeeds" 0 "$STATUS"
same "toolchain fails twice: three tries" 3 "$CALLS"
pinned=$(cat "$ROOT/verification/lean-toolchain")
same "toolchain: only the pinned toolchain is installed" "toolchain install $pinned" "$(sort -u "$WORK/calls")"

run toolchain 0 1 "$TOOLCHAIN_503"
same "toolchain keeps failing: fails" 1 "$STATUS"
same "toolchain keeps failing: three tries" 3 "$CALLS"
says "toolchain keeps failing: is named" "::error::could not download the Lean toolchain $pinned"

run toolchain 2 124 ""
same "a try that runs out of time: succeeds on the next" 0 "$STATUS"
same "a try that runs out of time: two tries" 2 "$CALLS"

# 2. Failures to install.
# local_failure <name> <elan|toolchain> <what it prints>
local_failure() {
    run "$2" 0 1 "$3"
    same "$1: fails" 1 "$STATUS"
    same "$1: one try" 1 "$CALLS"
    says "$1: is called an install failure" "::error::could not install "
    silent "$1: is not called a download failure" "::error::could not download"
}
local_failure "elan cannot be installed" elan "$BINARY_LOCAL"
local_failure "elan binary cannot be written" elan "$BINARY_DISK"
local_failure "toolchain cannot be installed" toolchain "$TOOLCHAIN_LOCAL"
local_failure "toolchain cannot be written" toolchain "$TOOLCHAIN_DISK"

# 3. The workflow. Two jobs run proofs: `lean` (every proof, the axiom check
# and every differential test) and `page-cache` (the nightly million cases of
# the page cache test, too long to share a job with the rest). Each installs
# through the script, builds and runs its differential test, once and bare.
LEAN="$ROOT/.github/workflows/lean.yml"
# job_lines <job>: the lines of one job of lean.yml, leading spaces dropped
job_lines() {
    awk -v job="  $1:" '$0 == job { on = 1; next } on && /^  [a-z][a-z0-9_-]*:$/ { on = 0 } on' "$LEAN" |
        sed 's/^ *//'
}
# once_in <job> <run line, a fixed string>: exactly one line of the job is this
once_in() {
    same "lean.yml: job $1: one line is [$2]" 1 "$(job_lines "$1" | grep -cxF -- "$2" || true)"
}
same "lean.yml: its jobs are lean and page-cache" "lean page-cache" \
    "$(awk '/^jobs:$/ { on = 1; next } on && /^[^ #]/ { on = 0 } on && /^  [a-z][a-z0-9_-]*:$/ { sub(/:$/, ""); sub(/^  /, ""); print }' "$LEAN" | tr '\n' ' ' | sed 's/ $//')"
for job in lean page-cache; do
    once_in "$job" 'run: ./scripts/ci-lean-install.sh elan'
    once_in "$job" 'run: ./scripts/ci-lean-install.sh toolchain'
    once_in "$job" 'run: lake build'
done
once_in lean 'run: lake env lean scripts/check_axioms.lean'
once_in lean 'run: cargo test -p trovato-kernel --test access_lean_differential_test --test edge_cache_lean_differential_test --test gather_lean_differential_test $PAGE_CACHE_TARGET --test permission_lean_differential_test --test stage_publish_lean_differential_test -- --nocapture'
# A pull request runs the page cache test in the lean job; the schedule, alone,
# leaves it to the page-cache job.
once_in lean "PAGE_CACHE_TARGET: \${{ github.event_name != 'schedule' && '--test page_cache_lean_differential_test' || '' }}"
once_in page-cache 'run: cargo test -p trovato-kernel --test page_cache_lean_differential_test -- --nocapture'
same "lean.yml: nothing is retried or optional in the workflow itself" "" \
    "$(grep -nE 'retry|continue-on-error' "$LEAN" | grep -vE '^[0-9]+: *#' || true)"

[ "$FAILS" -eq 0 ] || { echo "$FAILS test(s) failed"; exit 1; }
echo "ci-lean-install tests passed"
