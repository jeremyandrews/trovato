#!/usr/bin/env bash
# shellcheck disable=SC2015,SC2016 # `A && ok || bad`: ok never fails; single quotes hold literal placeholders
# Test load-network.sh against a fake kubectl: it keeps the pods it is given,
# lists a server pod to whoever asks (load-network.sh must never ask), and
# `exec` runs the command here, in a directory holding a stand in for the
# image's ./trovato, and the
# trovato-rs setup is a recording stand in (its own test is
# deploy/hosted/sites/trovato-rs/test-setup.sh), except in the last check,
# which runs the real one. No cluster. Run by scripts/ci-infra-check.sh.
#
#   deploy/aws/scripts/test-load-network.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILS=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAILS=$((FAILS + 1)); [[ ! -f "$WORK/log" ]] || sed 's/^/     /' "$WORK/log"; }

mkdir -p "$WORK/bin" "$WORK/server" "$WORK/state/users" "$WORK/state/pods" "$WORK/checkout"
export STATE="$WORK/state" FAKE_ROOT="$WORK/server" TMPDIR="$WORK"
: >"$STATE/imports"
: >"$STATE/kubectl.log"

# The fake kubectl: a Deployment (or NotFound), the work pods work-pod.sh
# makes and removes, a server pod for a listing, and `exec` runs what follows
# `--` in a pod that exists, with a /tmp of its own.
cat >"$WORK/bin/kubectl" <<'SH'
#!/usr/bin/env bash
echo "kubectl $*" >>"$STATE/kubectl.log"
[[ "$1" == --context ]] && shift 2
[[ "$1" == -n ]] && shift 2
case "$1 $2" in
"get deployment")
    [[ -z "${FAKE_NO_DEPLOYMENT:-}" ]] || { echo 'Error from server (NotFound): deployments.apps "trovato" not found' >&2; exit 1; }
    if [[ "$*" == *"-o json"* ]]; then
        echo '{"spec": {"template": {"metadata": {"labels": {"app.kubernetes.io/name": "trovato", "app.kubernetes.io/component": "server"}}, "spec": {"serviceAccountName": "trovato", "containers": [{"name": "trovato", "image": "repo@sha256:1", "ports": [{"containerPort": 3000}]}]}}}}'
    else echo deployment.apps/trovato; fi ;;
"get pods") echo trovato-abc ;;
"create -f") jq . >"$STATE/created.json"; cp "$STATE/created.json" "$STATE/pods/$(jq -r .metadata.name "$STATE/created.json").json" ;;
wait\ *) ;;
"get pod")
    [[ -f "$STATE/pods/$3.json" ]] || { echo "Error from server (NotFound): pods \"$3\" not found" >&2; exit 1; }
    cat "$STATE/pods/$3.json" ;;
"delete pod") rm -rf "$STATE/pods/$3.json" "$STATE/tmp-$3" ;;
exec\ *)
    [[ -f "$STATE/pods/${3#pod/}.json" ]] || { echo "fake kubectl: no pod $3" >&2; exit 1; }
    # The pod's own /tmp, an emptyDir: gone with the pod.
    export TMPDIR="$STATE/tmp-${3#pod/}"
    mkdir -p "$TMPDIR"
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
"config import") echo "import $(cd "$3" && ls | tr '\n' ' ')${4:-}" >>"$STATE/imports" ;;
"site static") echo "static $4: $(cd "$5" && find . -type f | sort | tr '\n' ' ')" >>"$STATE/imports" ;;
"site item") [[ -z "${FAKE_OLD_PAGE:-}" ]] || printf '0193a5a0-0b44-7000-8000-000000000001\tpage\tpublished\tSites built with Trovato\n' ;;
"item delete") echo "delete $3" >>"$STATE/imports" ;;
*) echo "stub trovato: unexpected $*" >&2; exit 1 ;;
esac
SH
# The trovato-rs setup: records what it was given, in order with the imports.
cat >"$WORK/setup.sh" <<'SH'
#!/usr/bin/env bash
echo "setup EXEC=[$TROVATO_EXEC] BIN=[$TROVATO_BIN] ARGS=[$*]" >>"$STATE/imports"
if [[ -n "${FAKE_SETUP_EARLY:-}" ]]; then echo "setup.sh: wrong checkout" >&2; exit 1; fi
if [[ -n "${FAKE_SETUP_INCOMPLETE:-}" ]]; then echo "setup.sh: done, except for: trovato_search" >&2; exit 1; fi
SH
# A slow tee, for the setup's stderr: setup.err must be complete before it is
# read, however late the tee writing it gets to run.
cat >"$WORK/bin/tee" <<SH
#!/usr/bin/env bash
[[ -z "\${FAKE_SLOW_TEE:-}" ]] || sleep 1
exec "$(command -v tee)" "\$@"
SH
chmod +x "$WORK"/bin/kubectl "$WORK"/bin/tee "$WORK"/server/trovato "$WORK"/setup.sh
export PATH="$WORK/bin:$PATH" SETUP_SCRIPT="$WORK/setup.sh"

# one_pod <first line of kubectl.log>: the invocation whose calls start there
# made at most one work pod, ran every exec in it and removed it; a line in
# $STATE/one-pod for each that did not.
one_pod() {
    local calls creates names deletes
    calls="$(sed -n "$1,\$p" "$STATE/kubectl.log")"
    creates="$(grep -c ' create -f -' <<<"$calls" || true)"
    names="$(grep -oE '(exec -i pod/|delete pod )trovato-work-[^ ]+' <<<"$calls" | sed -E 's/.*(trovato-work-)/\1/' | sort -u | wc -l | tr -d ' ')"
    deletes="$(grep -c ' delete pod trovato-work-' <<<"$calls" || true)"
    if ! [[ ("$creates" == 0 && "$names" == 0) || ("$creates" == 1 && "$names" == 1 && "$deletes" == 1) ]]; then
        echo "$creates creates, $names pods, $deletes deletes" >>"$STATE/one-pod"
    fi
}
: >"$STATE/one-pod"
run() { # run <arguments>: load-network.sh, checked by one_pod
    local from status=0
    from=$(($(wc -l <"$STATE/kubectl.log") + 1))
    bash "$HERE/load-network.sh" "$@" >"$WORK/log" 2>&1 || status=$?
    one_pod "$from"
    return "$status"
}

# 1. The network's front page alone: its config, what is stored already left
# alone, then its pictures, every file the repository's directory holds.
pictures="$(cd "$HERE/../../network-site/static" && find . -type f | sort | tr '\n' ' ')"
if run network &&
    [[ "$(sed -n 1p "$STATE/imports")" == "import item.0193a5a0"*variable.site_front_page.yml*--skip-unchanged ]] &&
    [[ "$(sed -n 2p "$STATE/imports")" == "static default: $pictures" && "$pictures" == *.webp* ]] &&
    [[ "$(wc -l <"$STATE/imports" | tr -d ' ')" == 2 ]]; then
    ok "the network's config and pictures are imported, and nothing else without --trovato-rs"
else bad "the network's front page import"; cat "$STATE/imports"; fi

# 1b. A site that still has the Basic Page the front page was: deleted once
# the new page is in.
: >"$STATE/imports"
if FAKE_OLD_PAGE=1 run network && [[ "$(sed -n '3,$p' "$STATE/imports")" == "delete 0193a5a0-0b44-7000-8000-000000000001" ]]; then
    ok "the page the front page was before is deleted, after the import"
else bad "the old front page"; cat "$STATE/imports"; fi

# 2. The owner is a new site account: no network user is needed, and the
# command that sets its password reads it unechoed.
: >"$STATE/imports"
if run network --trovato-rs "$WORK/checkout" alice &&
    grep -qF '  read -rs -p "Password: " PW; echo; printf "%s\n" "$PW" | deploy/aws/scripts/work-pod.sh network run user reset-password alice --site trovato-rs; unset PW' "$WORK/log" &&
    ! grep -q 'exec -i deploy/trovato' "$WORK/log" &&
    grep -q "read -rs" "$WORK/log" && grep -q 'rollout restart' "$WORK/log"; then
    ok "the site owner's password command is printed, through work-pod.sh, with no network user needed"
else bad "the owner's password command"; fi

# 3. With the owner: import first, then setup with the work pod's prefix.
: >"$STATE/imports"
if run network --trovato-rs "$WORK/checkout" alice &&
    sed -n 1p "$STATE/imports" | grep -q "^import item\." &&
    sed -n 3p "$STATE/imports" | grep -qE "^setup EXEC=\\[kubectl --context trovato -n network exec -i pod/trovato-work-[0-9]{14}-[0-9a-f]{8} --\\] BIN=\[./trovato\] ARGS=\[$WORK/checkout alice\]$"; then
    ok "the network import runs first, then setup.sh with the exec prefix"
else bad "import before setup, with the exec prefix"; cat "$STATE/imports"; fi

# 4. A rerun is clean and does the same.
cp "$STATE/imports" "$WORK/first"
: >"$STATE/imports"
pods() { sed -E 's/trovato-work-[0-9]{14}-[0-9a-f]{8}/trovato-work-POD/' "$1"; }
if run network --trovato-rs "$WORK/checkout" alice && diff -q <(pods "$WORK/first") <(pods "$STATE/imports") >/dev/null; then
    ok "a rerun is clean and does the same"
else bad "a rerun"; fi
for g in "$STATE/tmp-*" "$WORK/tmp.*"; do
    compgen -G "$g" >/dev/null && bad "a staging directory was left behind: $g" || ok "no staging directory is left behind (${g##*/})"
done

# 5. A plugin the image lacks: setup finished all it could, the script says so
# and fails; an early stop is not described as completion.
if FAKE_SLOW_TEE=1 FAKE_SETUP_INCOMPLETE=1 run network --trovato-rs "$WORK/checkout" alice; then
    bad "an incomplete setup must not look complete"
elif grep -q 'trovato_search' "$WORK/log" && grep -q 'finished all it could' "$WORK/log"; then
    ok "a plugin the image lacks is listed, not built"
else bad "an incomplete setup is reported"; fi
if FAKE_SLOW_TEE=1 FAKE_SETUP_EARLY=1 run network --trovato-rs "$WORK/checkout" alice; then
    bad "an early stop must fail"
elif grep -q 'stopped early' "$WORK/log" && ! grep -q 'finished all it could' "$WORK/log"; then
    ok "an early stop of setup is reported as one"
else bad "an early stop's message"; fi

# Every exec went to a work pod, one a run; no server pod was ever listed or
# named; every work pod was removed, after the failures too; and no local
# private directory is left.
if ! grep -E 'kubectl.* exec ' "$STATE/kubectl.log" | grep -qvE ' exec -i pod/trovato-work-[0-9]{14}-[0-9a-f]{8} -- '; then
    ok "every exec ran in a work pod"
else bad "an exec did not name a work pod"; fi
if ! grep -qE 'get pods|trovato-abc|deploy/trovato' "$STATE/kubectl.log"; then
    ok "no server pod is listed or named"
else bad "a server pod was used: $(grep -E 'get pods|trovato-abc|deploy/trovato' "$STATE/kubectl.log" | head -1)"; fi
runs="$(grep -c ' create -f -' "$STATE/kubectl.log" || true)"
if [[ "$runs" -gt 0 && -z "$(ls "$STATE/pods")" && ! -s "$STATE/one-pod" ]]; then
    ok "each load made one work pod, ran every call in it and removed it, on a failure too ($runs loads)"
else bad "a load used more or less than one work pod: $(ls "$STATE/pods") $(cat "$STATE/one-pod")"; fi
ls -d "$WORK"/trovato.* >/dev/null 2>&1 && bad "a private directory was left behind" || ok "no private directory is left behind"

# 6. A site with no servers, a bad site name, a bad usage.
if FAKE_NO_DEPLOYMENT=1 run network; then bad "a site with no servers"; else grep -q 'no servers yet' "$WORK/log" && ok "a site with no servers is refused" || bad "no servers message"; fi
if run network --trovato-rs "$WORK/checkout"; then bad "missing owner argument"; else ok "a missing owner argument is refused"; fi

# 7. The stock site, end to end: the real setup.sh, through the same exec
# prefix, adds the language the network lacks, imports the site's config, its
# docs and then its static files into the site, and names no plugin that is not
# in the kernel image.
cat >"$WORK/server/trovato" <<'SH'
#!/usr/bin/env bash
echo "trovato $*" >>"$STATE/calls"
case "$1 $2" in
"config import")
    into=network
    [[ "${4:-}" != --site ]] || into="$5"
    echo "$(basename "$3") $into: $(cd "$3" && ls | tr '\n' ' ')" >>"$STATE/imports" ;;
"config export")
    mkdir -p "$3"
    [[ -n "${5:-}" ]] || printf 'id: en\nis_default: true\nweight: 0\n' >"$3/language.en.yml" ;;
"plugin list")
    for p in trovato_blog trovato_seo trovato_search trovato_contact trovato_scheduled_publishing trovato_redirects trovato_comments trovato_spam trovato_media trovato_image_styles; do
        echo "$p 0.107.0 enabled yes 0"
    done ;;
"site member") printf 'alice\talice@example.invalid\towner\n' ;;
"site static") [[ "$3" != import ]] || echo "static $4: $(cd "$5" && find . -type f | sort | tr '\n' ' ')" >>"$STATE/imports" ;;
site\ *) ;;
theme\ *) [[ "$3" == --help ]] || echo "$*" >>"$STATE/imports" ;;
*) echo "stub trovato: unexpected $*" >&2; exit 1 ;;
esac
SH
stock="$WORK/stock"
mkdir -p "$stock/config/docs" "$stock/static/art" "$stock/static/css"
echo '<svg/>' >"$stock/static/art/icon.svg"
echo 'a {}' >"$stock/static/css/site.css"
printf 'id: it\nis_default: false\nweight: 10\n' >"$stock/config/language.it.yml"
for f in language.en item_type.blog item_type.page item_type.docs item_type.news item_type.front_page gather_query.site.front_listing \
    variable.llms_txt variable.site_front_page docs/redirect.a docs/url_alias.a url_alias.a; do
    echo "id: $f" >"$stock/config/$f.yml"
done
echo "query_id: blog_listing" >"$stock/config/gather_query.blog_listing.yml"
printf 'fields:\n  body: |\n    <p>a</p>\n  proof: |\n    <p>b</p>\n' >"$stock/config/item.0193b000-0000-7000-8000-000000000001.yml"
printf '    "body": "a",\n    "proof": "b"\n' >"$stock/config/item_translation.0193b000-0000-7000-8000-000000000001.it.yml"
printf 'fields:\n  body:\n' >"$stock/config/item.0193b000-0003-7000-8000-000000000009.yml"
git -C "$stock" init -q
git -C "$stock" add .
git -C "$stock" -c user.name=t -c user.email=t@example.invalid commit -qm site
: >"$STATE/imports"
if (unset SETUP_SCRIPT; TROVATO_SITE_REV="$(git -C "$stock" rev-parse HEAD)" run network --trovato-rs "$stock" alice) &&
    [[ "$(sed -n 1p "$STATE/imports")" == *"item.0193a5a0"* ]] &&
    [[ "$(sed -n 3p "$STATE/imports")" == "network network: language.it.yml " ]] &&
    [[ "$(sed -n 4p "$STATE/imports")" == "site trovato-rs: "*gather_query.site.front_listing.yml*"item_type.docs.yml item_type.front_page.yml item_type.news.yml"*variable.llms_txt.yml* ]] &&
    [[ "$(sed -n 5p "$STATE/imports")" == "docs trovato-rs: redirect.a.yml url_alias.a.yml " ]] &&
    [[ "$(sed -n 6,7p "$STATE/imports")" == "theme offer trovato_rs trovato-rs"$'\n'"theme set trovato.rs trovato_rs" ]] &&
    [[ "$(sed -n 8p "$STATE/imports")" == "static trovato-rs: ./art/icon.svg " ]] &&
    ! grep -q 'plugin install' "$STATE/calls"; then
    ok "the stock site loads through the pod: the network, the language it lacks, the site's config, its docs, its theme, then its static files"
else bad "the stock site through the real setup.sh"; cat "$STATE/imports"; fi

[[ ! -s "$STATE/one-pod" ]] && ok "the stock site's load used one work pod too" || bad "a load used more than one work pod: $(cat "$STATE/one-pod")"

echo
if [[ "$FAILS" -ne 0 ]]; then echo "$FAILS check(s) failed"; exit 1; fi
echo "load-network.sh: all checks passed"
