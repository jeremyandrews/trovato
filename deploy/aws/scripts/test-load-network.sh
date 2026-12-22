#!/usr/bin/env bash
# shellcheck disable=SC2015,SC2016 # `A && ok || bad`: ok never fails; single quotes hold literal placeholders
# Test load-network.sh against a fake kubectl: `exec` runs the command here,
# in a directory holding a stand in for the server's ./trovato, and the
# trovato-rs setup is a recording stand in (its own test is
# deploy/hosted/sites/trovato-rs/test-setup.sh). No cluster. Run by
# scripts/ci-infra-check.sh.
#
#   deploy/aws/scripts/test-load-network.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILS=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAILS=$((FAILS + 1)); [[ ! -f "$WORK/log" ]] || sed 's/^/     /' "$WORK/log"; }

mkdir -p "$WORK/bin" "$WORK/server" "$WORK/state/users" "$WORK/checkout"
export STATE="$WORK/state" FAKE_ROOT="$WORK/server" TMPDIR="$WORK"

# The fake kubectl: `get` succeeds (or is NotFound), `exec` runs what follows `--`.
cat >"$WORK/bin/kubectl" <<'SH'
#!/usr/bin/env bash
echo "kubectl $*" >>"$STATE/kubectl.log"
[[ "$1" == --context ]] && shift 2
[[ "$1" == -n ]] && { NS="$2"; shift 2; }
case "$1" in
get)
    [[ "$*" != *pods* ]] || { echo trovato-abc; exit 0; }
    [[ -z "${FAKE_NO_DEPLOYMENT:-}" ]] || { echo 'Error from server (NotFound): deployments.apps "trovato" not found' >&2; exit 1; }
    echo deployment.apps/trovato ;;
exec)
    while [[ "$1" != -- ]]; do shift; done
    shift
    cd "$FAKE_ROOT"
    exec "$@" ;;
*) echo "fake kubectl: unexpected $*" >&2; exit 1 ;;
esac
SH
# The server's ./trovato: records imports, records what it is asked.
cat >"$WORK/server/trovato" <<'SH'
#!/usr/bin/env bash
case "$1 $2" in
"config import") echo "import $(cd "$3" && ls | tr '\n' ' ')" >>"$STATE/imports" ;;
*) echo "stub trovato: unexpected $*" >&2; exit 1 ;;
esac
SH
# The trovato-rs setup: records what it was given, in order with the imports.
cat >"$WORK/setup.sh" <<'SH'
#!/usr/bin/env bash
echo "setup EXEC=[$TROVATO_EXEC] BIN=[$TROVATO_BIN] ARGS=[$*]" >>"$STATE/imports"
if [[ -n "${FAKE_SETUP_EARLY:-}" ]]; then echo "setup.sh: wrong checkout" >&2; exit 1; fi
if [[ -n "${FAKE_SETUP_INCOMPLETE:-}" ]]; then echo "setup.sh: done, except for: trovato_site" >&2; exit 1; fi
SH
chmod +x "$WORK"/bin/kubectl "$WORK"/server/trovato "$WORK"/setup.sh
export PATH="$WORK/bin:$PATH" SETUP_SCRIPT="$WORK/setup.sh"

run() { bash "$HERE/load-network.sh" "$@" >"$WORK/log" 2>&1; }

# 1. The network's config alone.
if run network && grep -q 'item\.0193a5a0.*variable.site_front_page.yml' "$STATE/imports" && [[ "$(wc -l <"$STATE/imports")" -eq 1 ]]; then
    ok "the network's config is imported, and nothing else without --trovato-rs"
else bad "the network's config import"; fi

# 2. The owner is a new site account: no network user is needed, and the
# command that sets its password reads it unechoed.
: >"$STATE/imports"
if run network --trovato-rs "$WORK/checkout" alice &&
    grep -q 'user reset-password alice --site trovato-rs' "$WORK/log" &&
    grep -q "read -rs" "$WORK/log" && grep -q 'rollout restart' "$WORK/log"; then
    ok "the site owner's password command is printed, with no network user needed"
else bad "the owner's password command"; fi

# 3. With the owner: import first, then setup with the exec prefix.
: >"$STATE/imports"
if run network --trovato-rs "$WORK/checkout" alice &&
    sed -n 1p "$STATE/imports" | grep -q "^import item\." &&
    sed -n 2p "$STATE/imports" | grep -q "^setup EXEC=\[kubectl --context trovato -n network exec -i pod/trovato-abc --\] BIN=\[./trovato\] ARGS=\[$WORK/checkout alice\]$"; then
    ok "the network import runs first, then setup.sh with the exec prefix"
else bad "import before setup, with the exec prefix"; cat "$STATE/imports"; fi

# 4. A rerun is clean and does the same.
cp "$STATE/imports" "$WORK/first"
: >"$STATE/imports"
if run network --trovato-rs "$WORK/checkout" alice && diff -q "$WORK/first" "$STATE/imports" >/dev/null; then
    ok "a rerun is clean and does the same"
else bad "a rerun"; fi
ls "$WORK"/tmp.* >/dev/null 2>&1 && bad "a staging directory was left behind" || ok "the staging directory is removed"

# 5. A plugin the image lacks: setup finished all it could, the script says so
# and fails; an early stop is not described as completion.
if FAKE_SETUP_INCOMPLETE=1 run network --trovato-rs "$WORK/checkout" alice; then
    bad "an incomplete setup must not look complete"
elif grep -q 'trovato_site' "$WORK/log" && grep -q 'finished all it could' "$WORK/log"; then
    ok "a plugin the image lacks is listed, not built"
else bad "an incomplete setup is reported"; fi
if FAKE_SETUP_EARLY=1 run network --trovato-rs "$WORK/checkout" alice; then
    bad "an early stop must fail"
elif grep -q 'stopped early' "$WORK/log" && ! grep -q 'finished all it could' "$WORK/log"; then
    ok "an early stop of setup is reported as one"
else bad "an early stop's message"; fi

# Every exec went to the one pod, and no local private directory is left.
if ! grep -E 'kubectl.* exec ' "$STATE/kubectl.log" | grep -qv 'pod/trovato-abc'; then
    ok "every exec ran in the one pod"
else bad "an exec did not name the pod"; fi
ls -d "$WORK"/trovato.* >/dev/null 2>&1 && bad "a private directory was left behind" || ok "no private directory is left behind"

# 6. A site with no servers, a bad site name, a bad usage.
if FAKE_NO_DEPLOYMENT=1 run network; then bad "a site with no servers"; else grep -q 'no servers yet' "$WORK/log" && ok "a site with no servers is refused" || bad "no servers message"; fi
if run network --trovato-rs "$WORK/checkout"; then bad "missing owner argument"; else ok "a missing owner argument is refused"; fi

echo
if [[ "$FAILS" -ne 0 ]]; then echo "$FAILS check(s) failed"; exit 1; fi
echo "load-network.sh: all checks passed"
