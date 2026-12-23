#!/usr/bin/env bash
#
# Tests for scripts/ci-retry.sh, the download retry of the infrastructure
# checks (B575at), and for its use in scripts/ci-infra-check.sh. Run by
# scripts/ci-infra-check.sh; needs nothing but bash, and pauses for no time.
#
#   1. the helper against a fake command: one that fails twice then succeeds
#      (three attempts, success), one that always fails (three attempts, its
#      exit code), one that succeeds at once (one attempt);
#   2. scripts/ci-infra-check.sh against a fake tofu whose first `init` fails:
#      the init is tried again and the check goes on, while a failing
#      `validate` runs once and fails the script, and every init shares one
#      provider cache that the script removes.
#
#   ./scripts/ci-retry-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
FAILS=0
export RETRY_PAUSE=0

pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }
# same <name> <want> <got>
same() { if [ "$2" = "$3" ]; then pass "$1"; else fail "$1: want [$2] got [$3]"; fi; }

# shellcheck source=scripts/ci-retry.sh
source "$ROOT/scripts/ci-retry.sh"

# A fake download: counts its calls in $WORK/<name>.calls and fails (exit 7)
# until the call numbered $2, from which it succeeds; 0 never succeeds.
cat >"$WORK/fake" <<'SH'
#!/usr/bin/env bash
calls="$1.calls"
n=$(( $(cat "$calls" 2>/dev/null || echo 0) + 1 ))
echo "$n" >"$calls"
if [ "$2" -ne 0 ] && [ "$n" -ge "$2" ]; then echo "fetched"; exit 0; fi
echo "connection reset on call $n" >&2
exit 7
SH
chmod +x "$WORK/fake"

# 1. The helper.
status=0
retry "flaky fetch" "$WORK/fake" "$WORK/flaky" 3 >"$WORK/flaky.out" 2>&1 || status=$?
same "fails twice then succeeds: the helper succeeds" 0 "$status"
same "fails twice then succeeds: three attempts" 3 "$(cat "$WORK/flaky.calls")"
if grep -q "flaky fetch: attempt 1 of 3 failed (exit 7)" "$WORK/flaky.out" &&
    grep -q "flaky fetch: attempt 2 of 3 failed (exit 7)" "$WORK/flaky.out" &&
    ! grep -q "attempt 3 of 3 failed" "$WORK/flaky.out" &&
    grep -q "connection reset on call 2" "$WORK/flaky.out"; then
    pass "fails twice then succeeds: each failed attempt is named, with its error"
else
    fail "fails twice then succeeds: each failed attempt is named, with its error: $(cat "$WORK/flaky.out")"
fi

status=0
retry "dead fetch" "$WORK/fake" "$WORK/dead" 0 >"$WORK/dead.out" 2>&1 || status=$?
same "always fails: the helper returns its exit code" 7 "$status"
same "always fails: it stops after three attempts" 3 "$(cat "$WORK/dead.calls")"
if grep -q "dead fetch: attempt 3 of 3 failed (exit 7)" "$WORK/dead.out" &&
    grep -q "connection reset on call 3" "$WORK/dead.out"; then
    pass "always fails: the last attempt and its original error are shown"
else
    fail "always fails: the last attempt and its original error are shown: $(cat "$WORK/dead.out")"
fi

status=0
retry "good fetch" "$WORK/fake" "$WORK/good" 1 >"$WORK/good.out" 2>&1 || status=$?
same "succeeds at once: the helper succeeds" 0 "$status"
same "succeeds at once: it ran once" 1 "$(cat "$WORK/good.calls")"
same "succeeds at once: its output is passed on, and nothing else" "fetched" "$(cat "$WORK/good.out")"

# Under set -e, as the scripts call it: a failure that persists stops the
# caller with the command's exit code.
status=0
bash -c 'set -euo pipefail; source "$1"; retry "dead under set -e" "$2" "$3" 0; echo "went on"' _ \
    "$ROOT/scripts/ci-retry.sh" "$WORK/fake" "$WORK/sete" >"$WORK/sete.out" 2>&1 || status=$?
same "under set -e: a persistent failure stops the caller with its exit code" 7 "$status"
if grep -q "went on" "$WORK/sete.out"; then fail "under set -e: the caller went on after the failure"; fi

# 2. scripts/ci-infra-check.sh with a fake tofu. Every call is logged as
# "<subcommand> <directory> <plugin cache dir> <data dir>", the cache dir as
# missing:<path> when no such directory exists; the first init fails, and
# validate fails in the directory named by FAKE_VALIDATE_FAILS.
cat >"$WORK/tofu" <<'SH'
#!/usr/bin/env bash
dir=.
case "$1" in (-chdir=*) dir="${1#-chdir=}"; shift ;; esac
cache="${TF_PLUGIN_CACHE_DIR:-none}"
[ "$cache" = none ] || [ -d "$cache" ] || cache="missing:$cache"
echo "$1 ${dir##*/deploy/aws/} $cache ${TF_DATA_DIR:-none}" >>"$FAKE_LOG"
case "$1" in
    (init)
        if [ ! -e "$FAKE_LOG.init-failed" ]; then
            : >"$FAKE_LOG.init-failed"
            echo "Error: Failed to install provider: context deadline exceeded" >&2
            exit 1
        fi ;;
    (validate)
        if [ "$dir" = "$FAKE_AWS/$FAKE_VALIDATE_FAILS" ]; then
            echo "Error: Unsupported argument" >&2
            exit 1
        fi ;;
esac
exit 0
SH
chmod +x "$WORK/tofu"

# infra <name> <directory whose validate fails>: runs the check, which stops
# at that validate, before it reaches anything that needs Docker. With no
# provider cache of its own, as on a laptop: the one it makes is its to remove.
infra() {
    local status=0
    FAKE_LOG="$WORK/$1.log" FAKE_AWS="$ROOT/deploy/aws" FAKE_VALIDATE_FAILS="$2" TOFU="$WORK/tofu" KUBECONFORM=true \
        TF_PLUGIN_CACHE_DIR='' CI_RETRY_TEST_NESTED=1 bash "$ROOT/scripts/ci-infra-check.sh" >"$WORK/$1.out" 2>&1 || status=$?
    echo "$status"
}

status=$(infra last envs/scratch)
same "init fails once: the script fails at the last validate" 1 "$status"
same "init fails once: init is tried again in bootstrap, then once per directory" \
    "init bootstrap|init bootstrap|validate bootstrap|init envs/management|validate envs/management|init envs/log-archive|validate envs/log-archive|init envs/eu-south-1-prod|validate envs/eu-south-1-prod|init envs/scratch|validate envs/scratch" \
    "$(grep -E '^(init|validate) ' "$WORK/last.log" | cut -d' ' -f1-2 | paste -sd'|' -)"
if grep -q "tofu init bootstrap: attempt 1 of 3 failed (exit 1)" "$WORK/last.out" &&
    grep -q "context deadline exceeded" "$WORK/last.out"; then
    pass "init fails once: the failed attempt is named, with tofu's error"
else
    fail "init fails once: the failed attempt is named, with tofu's error: $(cat "$WORK/last.out")"
fi
caches=$(grep '^init ' "$WORK/last.log" | cut -d' ' -f3 | sort -u)
if [ "$(printf '%s\n' "$caches" | wc -l | tr -d ' ')" = 1 ] && [ "$caches" != none ] && [ "${caches#missing:}" = "$caches" ]; then
    pass "every init shares one provider cache"
    if [ -e "$caches" ]; then fail "the provider cache $caches is left behind"; else pass "the script removes the provider cache"; fi
else
    fail "every init shares one provider cache: got [$caches]"
fi
# The providers each init links from that cache go to a .terraform of its
# own in the script's temporary directory, which validate reads and the
# script removes: one in the checkout would be left pointing at nothing.
data_ok=1
for dir in bootstrap envs/management envs/log-archive envs/eu-south-1-prod envs/scratch; do
    data=$(grep -E "^(init|validate) $dir " "$WORK/last.log" | cut -d' ' -f4 | sort -u)
    case "$data" in
        (none|"$ROOT"/*|*$'\n'*) data_ok=0; fail "$dir: init and validate use one .terraform outside the checkout: got [$data]" ;;
        (*) if [ -e "$data" ]; then data_ok=0; fail "$dir: its .terraform $data is left behind"; fi ;;
    esac
done
[ "$data_ok" = 0 ] || pass "each directory's .terraform is outside the checkout, and removed"

status=$(infra first bootstrap)
same "validate fails: the script fails" 1 "$status"
same "validate fails: it runs once, and nothing after it" "init bootstrap|init bootstrap|validate bootstrap" \
    "$(grep -E '^(init|validate) ' "$WORK/first.log" | cut -d' ' -f1-2 | paste -sd'|' -)"
if grep -q "Unsupported argument" "$WORK/first.out"; then pass "validate fails: its error is shown"
else fail "validate fails: its error is shown: $(cat "$WORK/first.out")"; fi
if grep -q "validate.*attempt" "$WORK/first.out"; then fail "validate fails: it was retried"; fi

[ "$FAILS" -eq 0 ] || { echo "$FAILS retry check(s) failed"; exit 1; }
echo "all retry checks passed"
