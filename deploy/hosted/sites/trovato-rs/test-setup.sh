#!/usr/bin/env bash
# Tests for deploy/hosted/sites/trovato-rs/setup.sh against a stand in for the
# trovato CLI that keeps the install's state in files and answers with the
# CLI's own messages, and a fixture trovato-site checkout. No install, no
# network. Run by scripts/ci-infra-check.sh.
#
#   deploy/hosted/sites/trovato-rs/test-setup.sh
set -euo pipefail

SETUP="$(cd "$(dirname "$0")" && pwd)/setup.sh"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
FAILS=0

pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); sed 's/^/     /' "$WORK/log"; }

# The stand in. State: blog/<name>/owner, blog/<name>/domains,
# plugin/<name> (status), policy/<name>, on/<blog>/<plugin>, imports; on_disk
# lists plugins found but not installed, not_on_disk installed ones whose
# module is gone.
cat >"$WORK/trovato" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
S=$STUB_STATE
case "$1 $2" in
"blog create")
    [ ! -d "$S/blog/$3" ] || { echo "Error: a blog named $3 already exists" >&2; exit 1; }
    mkdir -p "$S/blog/$3"; echo "$5" >"$S/blog/$3/owner"; echo "$7" >>"$S/blog/$3/domains" ;;
"blog member")
    printf '%s\t%s@example.invalid\towner\n' "$(cat "$S/blog/$4/owner")" "$(cat "$S/blog/$4/owner")" ;;
"blog domain")
    ! grep -qx "$5" "$S/blog/$4/domains" || { echo "Error: $5 is already a domain of $4" >&2; exit 1; }
    echo "$5" >>"$S/blog/$4/domains" ;;
"blog plugin")
    [ -f "$S/plugin/$5" ] || { echo "Error: plugin \"$5\" is not installed" >&2; exit 1; }
    [ "$(cat "$S/policy/$5" 2>/dev/null || echo required)" != required ] ||
        { echo "Error: $5 is required: it runs on every blog (change it with \`trovato plugin policy\`)" >&2; exit 1; }
    mkdir -p "$S/on/$4"
    if [ "$3" = enable ]; then touch "$S/on/$4/$5"; else rm -f "$S/on/$4/$5"; fi ;;
"plugin list")
    echo "PLUGIN               VERSION      STATUS         AUTO-ENABLE   MIGRATIONS"
    for p in "$S"/plugin/*; do
        if grep -qx "$(basename "$p")" "$S/not_on_disk" 2>/dev/null; then
            printf '%-20s %-12s %-14s %-13s ? (not on disk)\n' "$(basename "$p")" 0.1.0 "$(cat "$p")" "?"
        else
            printf '%-20s %-12s %-14s %-13s %s\n' "$(basename "$p")" 0.1.0 "$(cat "$p")" no 0
        fi
    done
    for p in $(cat "$S/on_disk"); do [ -f "$S/plugin/$p" ] || printf '%-20s %-12s %-14s %-13s %s\n' "$p" 0.1.0 "not installed" no 0; done ;;
"plugin install"|"plugin enable") echo enabled >"$S/plugin/$3" ;;
"plugin disable") echo disabled >"$S/plugin/$3" ;;
"plugin policy")
    [ ! -f "$S/fail_policy" ] || { echo "Error: the change could not be stored" >&2; exit 1; }
    echo "$4" >"$S/policy/$3" ;;
"config import")
    [ -d "$3" ] || { echo "Error: no such directory $3" >&2; exit 1; }
    echo "$3 ${5:-network} $(cd "$3" && ls | tr '\n' ' ')" >>"$S/imports" ;;
*) echo "stub: unexpected $*" >&2; exit 1 ;;
esac
SH
chmod +x "$WORK/trovato"

# A trovato-site checkout and the catalogue pinning it.
SITE="$WORK/site"
mkdir -p "$SITE/plugins/trovato_site" "$SITE/config/docs"
touch "$SITE/plugins/trovato_site/trovato_site.info.toml"
for f in language.en.yml language.it.yml item_type.blog.yml item_type.page.yml \
    gather_query.blog_listing.yml item_type.news.yml docs/item.one.yml; do
    echo "id: $f" >"$SITE/config/$f"
done
git -C "$SITE" init -q
git -C "$SITE" add .
git -C "$SITE" -c user.name=t -c user.email=t@example.invalid commit -qm site
printf '[[plugin]]\nname = "trovato_site"\ngit = "x"\nrev = "%s"\npackage = "trovato_site"\n' \
    "$(git -C "$SITE" rev-parse HEAD)" >"$WORK/catalogue.toml"

# fresh: an install with an `operator`, the ten in tree plugins enabled
# (comments blog_choice) and trovato_site on disk, not installed.
fresh() {
    export STUB_STATE="$WORK/state"
    rm -rf "$STUB_STATE"
    mkdir -p "$STUB_STATE/blog/default" "$STUB_STATE/plugin" "$STUB_STATE/policy"
    for p in trovato_blog trovato_seo trovato_search trovato_contact trovato_scheduled_publishing \
        trovato_redirects trovato_comments trovato_spam trovato_media trovato_image_styles; do
        echo enabled >"$STUB_STATE/plugin/$p"
    done
    echo blog_choice >"$STUB_STATE/policy/trovato_comments"
    echo trovato_site >"$STUB_STATE/on_disk"
}

setup() {
    CATALOGUE="$WORK/catalogue.toml" TROVATO_BIN="$WORK/trovato" "$SETUP" "$SITE" "${1:-operator}" >"$WORK/log" 2>&1
}

# state: every file of the stand in's state but the import log, with contents.
state() { (cd "$STUB_STATE" && find . -type f ! -name imports | sort | while read -r f; do echo "$f: $(cat "$f")"; done); }

fresh
if setup && [ "$(cat "$STUB_STATE/policy/trovato_site")" = operator_assigned ] &&
    [ -f "$STUB_STATE/on/trovato-rs/trovato_site" ] && [ ! -e "$STUB_STATE/on/default/trovato_site" ] &&
    [ "$(cat "$STUB_STATE/plugin/trovato_site")" = enabled ]; then
    pass "trovato_site is installed, operator assigned and on trovato-rs alone"
else
    fail "trovato_site is installed, operator assigned and on trovato-rs alone"
fi
if grep -q 'network network language.en.yml language.it.yml' "$STUB_STATE/imports" &&
    grep -q '/site trovato-rs ' "$STUB_STATE/imports" && ! grep '/site trovato-rs ' "$STUB_STATE/imports" | grep -q item_type.page &&
    grep -q '/site/docs trovato-rs item.one.yml' "$STUB_STATE/imports"; then
    pass "the languages go to the network, the config and docs to the blog, without the network's types"
else
    fail "the languages go to the network, the config and docs to the blog"; sed 's/^/     /' "$STUB_STATE/imports"
fi

state >"$WORK/before"
if setup && state | diff "$WORK/before" - >/dev/null; then
    pass "a second run changes no blog, domain or plugin state"
else
    fail "a second run changes no blog, domain or plugin state"
fi

fresh
mkdir -p "$STUB_STATE/blog/trovato-rs"; echo mallory >"$STUB_STATE/blog/trovato-rs/owner"; touch "$STUB_STATE/blog/trovato-rs/domains"
state >"$WORK/before"
if ! setup && state | diff "$WORK/before" - >/dev/null && grep -q 'operator does not own it' "$WORK/log"; then
    pass "a blog of that name another user owns is refused with nothing changed"
else
    fail "a blog of that name another user owns is refused with nothing changed"
fi

fresh
touch "$STUB_STATE/fail_policy"
if ! setup && [ "$(cat "$STUB_STATE/plugin/trovato_site")" = disabled ]; then
    pass "a policy that cannot be stored leaves trovato_site disabled, not required"
else
    fail "a policy that cannot be stored leaves trovato_site disabled, not required"
fi
rm "$STUB_STATE/fail_policy"
if setup && [ "$(cat "$STUB_STATE/plugin/trovato_site")" = enabled ] && [ -f "$STUB_STATE/on/trovato-rs/trovato_site" ]; then
    pass "the next run enables the disabled trovato_site once it is operator assigned"
else
    fail "the next run enables the disabled trovato_site once it is operator assigned"
fi

fresh
echo enabled >"$STUB_STATE/plugin/trovato_site"; : >"$STUB_STATE/on_disk"; echo trovato_site >"$STUB_STATE/not_on_disk"
if ! setup && grep -q 'trovato_site is not on this install' "$WORK/log" && [ ! -e "$STUB_STATE/policy/trovato_site" ]; then
    pass "a plugin whose module is not on disk is not assigned"
else
    fail "a plugin whose module is not on disk is not assigned"
fi

fresh
echo changed >"$SITE/config/item_type.news.yml"
if ! setup && grep -q 'with config/ unchanged' "$WORK/log" && [ ! -d "$STUB_STATE/blog/trovato-rs" ]; then
    pass "a checkout whose config differs from the pinned commit is refused before any change"
else
    fail "a checkout whose config differs from the pinned commit is refused before any change"
fi
git -C "$SITE" checkout -q -- config

if [ "$FAILS" -ne 0 ]; then
    echo "$FAILS failed"
    exit 1
fi
echo "setup tests passed"
