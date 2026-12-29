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

# The stand in. State: site/<name>/owner, site/<name>/domains,
# plugin/<name> (status), policy/<name>, on/<site>/<plugin>, imports; on_disk
# lists plugins found but not installed, not_on_disk installed ones whose
# module is gone; role/<site>/<role> a permission a line; old_roles (kernel
# 0.107.0) has no `site role list`, no `site static`
# and no `theme offer`; held/ what an export of
# the site writes; languages/ the network's own languages; static/<site>/ a
# site's static files, and static_writes a line for each one stored;
# offered/<site>/<theme>, site/<name>/theme, and theme_writes a line for each
# change of either; no_theme an install whose THEMES_DIR lacks the theme.
cat >"$WORK/trovato" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
S=$STUB_STATE
case "$1 $2" in
"site create")
    [ ! -d "$S/site/$3" ] || { echo "Error: a site named $3 already exists" >&2; exit 1; }
    mkdir -p "$S/site/$3"; echo "$5" >"$S/site/$3/owner"; echo "$7" >>"$S/site/$3/domains" ;;
"site member")
    printf '%s\t%s@example.invalid\towner\n' "$(cat "$S/site/$4/owner")" "$(cat "$S/site/$4/owner")" ;;
"site domain")
    if [ "$3" = primary ]; then echo "$5" >"$S/site/$4/primary"; exit 0; fi
    ! grep -qx "$5" "$S/site/$4/domains" || { echo "Error: $5 is already a domain of $4" >&2; exit 1; }
    echo "$5" >>"$S/site/$4/domains" ;;
"site role")
    # The built in roles exist; any other name would add a role.
    if [ "$3" = list ]; then
        [ ! -f "$S/old_roles" ] || { echo "error: unrecognized subcommand 'list'" >&2; exit 2; }
        [ -f "$S/role/$4/$5" ]; exit
    fi
    mkdir -p "$S/role/$4"; touch "$S/role/$4/$5"
    grep -qx "$7" "$S/role/$4/$5" || echo "$7" >>"$S/role/$4/$5" ;;
"site static")
    [ ! -f "$S/old_roles" ] || { echo "error: unrecognized subcommand 'static'" >&2; exit 2; }
    [ "$3" != --help ] || exit 0
    [ "$3" = import ] && [ -d "$5" ] || exit 1
    (cd "$5" && find . -type f | sort) | while read -r f; do
        cmp -s "$5/$f" "$S/static/$4/$f" || echo "$f" >>"$S/static_writes"
    done
    rm -rf "$S/static/$4"; mkdir -p "$S/static"; cp -R "$5" "$S/static/$4" ;;
"site plugin")
    [ -f "$S/plugin/$5" ] || { echo "Error: plugin \"$5\" is not installed" >&2; exit 1; }
    [ "$(cat "$S/policy/$5" 2>/dev/null || echo required)" != required ] ||
        { echo "Error: $5 is required: it runs on every site (change it with \`trovato plugin policy\`)" >&2; exit 1; }
    mkdir -p "$S/on/$4"
    if [ "$3" = enable ]; then touch "$S/on/$4/$5"; else rm -f "$S/on/$4/$5"; fi ;;
"plugin list")
    echo "PLUGIN               VERSION      STATUS         AUTO-ENABLE   MIGRATIONS"
    for p in "$S"/plugin/*; do
        if grep -qx "$(basename "$p")" "$S/not_on_disk" 2>/dev/null; then
            printf '%-20s %-12s %-14s %-13s ? (not on disk)\n' "$(basename "$p")" 0.1.0 "$(cat "$p")" "?"
        elif grep -qx "$(basename "$p")" "$S/refused" 2>/dev/null; then
            printf '%-20s %-12s %-14s %-13s ? (not loaded, see below)\n' "$(basename "$p")" 0.1.0 "$(cat "$p")" "?"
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
"theme offer")
    [ ! -f "$S/old_roles" ] || { echo "error: unrecognized subcommand 'offer'" >&2; exit 2; }
    [ "$3" != --help ] || exit 0
    [ ! -f "$S/no_theme" ] || { echo "Error: The theme $3 is not installed." >&2; exit 1; }
    [ -d "$S/site/$4" ] || { echo "Error: There is no site named $4." >&2; exit 1; }
    mkdir -p "$S/offered/$4"
    [ -f "$S/offered/$4/$3" ] || { touch "$S/offered/$4/$3"; echo "$3 $4" >>"$S/theme_writes"; } ;;
"theme set")
    # A site is known by its host, and may choose what it was offered.
    site=$(cd "$S/site" && grep -lx "$3" */domains | cut -d/ -f1)
    [ -f "$S/offered/$site/$4" ] || { echo "Error: The theme $4 is not offered to this site." >&2; exit 1; }
    [ "$(cat "$S/site/$site/theme" 2>/dev/null)" = "$4" ] || { echo "$4" >"$S/site/$site/theme"; echo "$3 $4" >>"$S/theme_writes"; } ;;
"config import")
    [ -d "$3" ] || { echo "Error: no such directory $3" >&2; exit 1; }
    echo "$3 ${5:-network} $(cd "$3" && ls | tr '\n' ' ')" >>"$S/imports"
    rm -rf "$S/imported/$(basename "$3")"; mkdir -p "$S/imported"; cp -R "$3" "$S/imported/"
    [ -n "${5:-}" ] || cp "$3"/language.*.yml "$S/languages/" ;;
"config export")
    mkdir -p "$3"
    if [ -z "${5:-}" ]; then cp "$S"/languages/* "$3/"; elif [ -d "$S/held" ]; then cp "$S"/held/* "$3/"; fi ;;
*) echo "stub: unexpected $*" >&2; exit 1 ;;
esac
SH
chmod +x "$WORK/trovato"

# A trovato-site checkout, with the files setup.sh rewrites in the shape
# trovato-site has them.
SITE="$WORK/site"
FRONT=0193b000-0000-7000-8000-000000000001
JEREMY=0193b000-0003-7000-8000-000000000009
mkdir -p "$SITE/config/docs"
printf 'id: en\nlabel: English\nis_default: true\nweight: 0\n' >"$SITE/config/language.en.yml"
printf 'id: it\nlabel: Italiano\nis_default: false\nweight: 10\n' >"$SITE/config/language.it.yml"
mkdir -p "$SITE/static/art/inline" "$SITE/static/css" "$SITE/static/js" "$SITE/static/fonts" "$SITE/static/docs/raw"
echo '<svg/>' >"$SITE/static/art/icon.svg"
mkdir -p "$SITE/config/files"
echo photo >"$SITE/config/files/jeremy-andrews.jpg"
echo '# Install' >"$SITE/static/docs/raw/install.md"
for f in art/inline/hero.svg art/inline/hero.html css/site.css js/x.js fonts/OFL.txt fonts/a.woff2 page.html; do
    echo x >"$SITE/static/$f"
done
echo '*.ignored.txt' >"$SITE/.gitignore"
echo x >"$SITE/static/local.ignored.txt"
for f in item_type.blog.yml item_type.page.yml \
    item_type.news.yml item_type.docs.yml item_type.front_page.yml variable.llms_txt.yml docs/redirect.one.yml; do
    echo "id: $f" >"$SITE/config/$f"
done
# Three documentation pages, whose files are not in reading order.
page() { # <id> <weight> <section_key> <section> <title>
    printf "fields:\n  html:\n    value: |\n      title: Not this\n  section: %s\n  section_key: %s\n  weight: %s\nid: '%s'\ntitle: %s\n" "$4" "$3" "$2" "$1" "$5" >"$SITE/config/docs/item.$1.yml"
    printf "alias: /learn/%s\nid: 'x%s'\nsource: /item/%s\n" "$1" "$1" "$1" >"$SITE/config/docs/url_alias.$1.yml"
}
page aa 110 start "Start here" "Installing"
page bb 140 tutorial "The tutorial" "'Part 1: Hello'"
page cc 100 start "Start here" "Read me first"
printf 'id: a\ncreated: 1\n' >"$SITE/config/url_alias.a.yml"
printf 'id: b\ncreated: 1\nchanged: 2\n' >"$SITE/config/docs/url_alias.b.yml"
printf 'query_id: blog_listing\nlabel: Blog posts\n' >"$SITE/config/gather_query.blog_listing.yml"
printf 'id: x\nfields:\n  body: |\n    <p>One</p>\n\n    <p>Two</p>\n  proof: |\n    <section>\n      <a>\n    </section>\n' >"$SITE/config/item.$FRONT.yml"
printf '{\n  "fields": {\n    "body": "<p>Uno</p>",\n    "proof": "<a href=\\"/it\\">Due</a>"\n  }\n}\n' >"$SITE/config/item_translation.$FRONT.it.yml"
printf 'fields:\n  field_photo: m\n  body:\n    value: Hi\n' >"$SITE/config/item.$JEREMY.yml"
git -C "$SITE" init -q
git -C "$SITE" add .
git -C "$SITE" -c user.name=t -c user.email=t@example.invalid commit -qm site
REV=$(git -C "$SITE" rev-parse HEAD)

# fresh: an install with the ten in tree plugins the site uses as a new network
# has them: three off (search disabled, contact and spam not installed), the
# rest enabled (comments site_choice).
fresh() {
    export STUB_STATE="$WORK/state"
    rm -rf "$STUB_STATE"
    mkdir -p "$STUB_STATE/site/default" "$STUB_STATE/plugin" "$STUB_STATE/policy"
    for p in trovato_blog trovato_seo trovato_scheduled_publishing trovato_redirects trovato_comments \
        trovato_media trovato_image_styles; do
        echo enabled >"$STUB_STATE/plugin/$p"
    done
    echo site_choice >"$STUB_STATE/policy/trovato_comments"
    echo disabled >"$STUB_STATE/plugin/trovato_search"
    printf 'trovato_contact\ntrovato_spam\n' >"$STUB_STATE/on_disk"
    mkdir "$STUB_STATE/languages"
    printf 'id: en\nlabel: English\ndirection: ltr\nis_default: true\nweight: 0\n' >"$STUB_STATE/languages/language.en.yml"
    mkdir -p "$STUB_STATE/role/trovato-rs"; touch "$STUB_STATE/role/trovato-rs/anonymous" "$STUB_STATE/role/trovato-rs/authenticated"
}

setup() {
    TROVATO_SITE_REV="$REV" TROVATO_BIN="$WORK/trovato" "$SETUP" "$SITE" "${1:-operator}" >"$WORK/log" 2>&1
}

# state: every file of the stand in's state but the import log, with contents.
state() { (cd "$STUB_STATE" && find . -type f ! -name imports ! -path './imported/*' | sort | while read -r f; do echo "$f: $(cat "$f")"; done); }

fresh
only_here=1
setup || only_here=0
for p in trovato_search trovato_contact trovato_spam; do
    [ "$(cat "$STUB_STATE/policy/$p")" = operator_assigned ] && [ "$(cat "$STUB_STATE/plugin/$p")" = enabled ] &&
        [ -f "$STUB_STATE/on/trovato-rs/$p" ] && [ ! -e "$STUB_STATE/on/default/$p" ] || only_here=0
done
if [ "$only_here" = 1 ]; then
    pass "a plugin the network does not run is enabled, operator assigned and on trovato-rs alone"
else
    fail "a plugin the network does not run is enabled, operator assigned and on trovato-rs alone"
fi
if [ ! -e "$STUB_STATE/policy/trovato_blog" ] && [ "$(cat "$STUB_STATE/policy/trovato_comments")" = site_choice ] &&
    [ -f "$STUB_STATE/on/trovato-rs/trovato_comments" ]; then
    pass "a plugin the network runs keeps its policy"
else
    fail "a plugin the network runs keeps its policy"
fi
if [ "$(cat "$STUB_STATE/site/trovato-rs/primary")" = trovato.rs ]; then
    pass "trovato.rs is the site's primary domain"
else
    fail "trovato.rs is the site's primary domain"
fi
if [ "$(cat "$STUB_STATE/role/trovato-rs/anonymous")" = "access site-wide contact form" ] &&
    [ "$(cat "$STUB_STATE/role/trovato-rs/authenticated")" = "access site-wide contact form" ] &&
    [ ! -e "$STUB_STATE/role/trovato-rs/anonymous user" ]; then
    pass "the site's visitors may use the contact form"
else
    fail "the site's visitors may use the contact form"
fi
staged="$STUB_STATE/imported/site"
if grep -q 'network network language.it.yml $' "$STUB_STATE/imports" &&
    grep -q '/site trovato-rs ' "$STUB_STATE/imports" && ! grep -qE '/site trovato-rs .*(item_type.page|item_type.blog|gather_query.blog_listing)' "$STUB_STATE/imports" &&
    [ "$(tail -n 1 "$STUB_STATE/imports" | sed 's/^.*\/site\/docs/docs/')" = "docs trovato-rs item.aa.yml item.bb.yml item.cc.yml redirect.one.yml url_alias.aa.yml url_alias.b.yml url_alias.bb.yml url_alias.cc.yml " ] &&
    [ -e "$staged/item_type.docs.yml" ] && [ -e "$staged/item_type.front_page.yml" ] && [ -e "$staged/variable.llms_txt.yml" ]; then
    pass "the languages go to the network, then the config and the docs to the site, without the network's types"
else
    fail "the languages go to the network, then the config and the docs to the site"; sed 's/^/     /' "$STUB_STATE/imports"
fi
if grep -qx 'query_id: site.blog_listing' "$staged/gather_query.site.blog_listing.yml" && grep -qx 'label: Blog posts' "$staged/gather_query.site.blog_listing.yml" &&
    grep -qx 'value: Trovato' "$staged/variable.site_name.yml" && grep -qx 'alias: /blog' "$staged"/url_alias.0193b000-0004-7003-*.yml; then
    pass "the blog listing is loaded under the site's name, with its address, and the site has its own name"
else
    fail "the blog listing is loaded under the site's name"
fi
printf 'id: x\nfields:\n  body:\n    format: full_html\n    value: |\n      <p>One</p>\n\n      <p>Two</p>\n  proof:\n    format: full_html\n    value: |\n      <section>\n        <a>\n      </section>\n' >"$WORK/front"
printf '{\n  "fields": {\n    "body": {"format": "full_html", "value": "<p>Uno</p>"},\n    "proof": {"format": "full_html", "value": "<a href=\\"/it\\">Due</a>"}\n  }\n}\n' >"$WORK/front.it"
if diff "$WORK/front" "$staged/item.$FRONT.yml" >>"$WORK/log" && diff "$WORK/front.it" "$staged/item_translation.$FRONT.it.yml" >>"$WORK/log"; then
    pass "the front page's fields get a text format, in both languages"
else
    fail "the front page's fields get a text format, in both languages"
fi
# The docs menu, as path, title, parent and weight, by weight.
docs_menu() {
    grep -lx "menu_name: docs" "$staged"/menu_link.*.yml | while read -r f; do
        awk '{ v = $0; sub(/^[a-z_]*: /, "", v) } /^path/ { p = v } /^title/ { t = v } /^parent_id/ { r = v } /^weight/ { w = v } /^id/ { i = v } END { print w "|" (r == "null" ? 0 : 1) "|" i "|" p "|" t "|" r }' "$f"
    done | sort -t'|' -k1,1n -k2,2n | cut -d'|' -f3-
}
S1=0193b000-0005-7000-8000-000000000101
S2=0193b000-0005-7000-8000-000000000102
printf '%s\n' "$S1|'#start'|Start here|null" "cc|/learn/cc|Read me first|$S1" "aa|/learn/aa|Installing|$S1" \
    "$S2|'#tutorial'|The tutorial|null" "bb|/learn/bb|'Part 1: Hello'|$S2" >"$WORK/menu"
if docs_menu | diff "$WORK/menu" - >>"$WORK/log"; then
    pass "the docs menu holds each section and its pages, in the order of the documentation"
else
    fail "the docs menu holds each section and its pages, in the order of the documentation"
fi
if [ "$(cat "$STUB_STATE/site/trovato-rs/theme")" = trovato_rs ] && [ "$(ls "$STUB_STATE/offered")" = trovato-rs ] &&
    [ ! -e "$STUB_STATE/site/default/theme" ] && [ "$(wc -l <"$STUB_STATE/theme_writes")" -eq 2 ]; then
    pass "the site gets its own theme, which no other site is offered"
else
    fail "the site gets its own theme, which no other site is offered"
fi
if ! grep -q field_photo "$staged/item.$JEREMY.yml" && grep -qx 'changed: 1785542400' "$staged/url_alias.a.yml" &&
    [ "$(grep -c '^changed:' "$staged/docs/url_alias.b.yml")" = 1 ]; then
    pass "the photo the network's page type cannot hold is left out, and every alias says when it changed"
else
    fail "the photo is left out, and every alias says when it changed"
fi
if ! grep -q '/retired ' "$STUB_STATE/imports" && [ -z "$(git -C "$SITE" status --porcelain)" ]; then
    pass "nothing is retired on a new site, and the checkout is untouched"
else
    fail "nothing is retired on a new site, and the checkout is untouched"
fi

if [ "$(cd "$STUB_STATE/static/trovato-rs" && find . -type f | sort | tr '\n' ' ')" = "./art/icon.svg ./docs/raw/install.md ./photos/jeremy-andrews.jpg " ] &&
    grep -qx '# Install' "$STUB_STATE/static/trovato-rs/docs/raw/install.md"; then
    pass "the site's images and documents are imported, without its styles, scripts, fonts, markup or untracked files"
else
    fail "the site's images and documents are imported, and nothing else"
fi
if grep -qx 'weight: 1' "$STUB_STATE/languages/language.it.yml" && grep -qx 'is_default: false' "$STUB_STATE/languages/language.it.yml"; then
    pass "a network without Italian gets it last"
else
    fail "a network without Italian gets it last"
fi

state >"$WORK/before"
if setup && state | diff "$WORK/before" - >/dev/null; then
    pass "a second run changes no site, domain, plugin, language, theme or static file"
else
    fail "a second run changes no site, domain, plugin, language, theme or static file"
fi

mkdir "$WORK/bin"
cat >"$WORK/bin/git" <<EOF
#!/bin/bash
case " \$* " in *" ls-files "*) printf 'static/art/icon.svg\\0'; exit 128 ;; esac
exec "$(command -v git)" "\$@"
EOF
chmod +x "$WORK/bin/git"
cp -R "$STUB_STATE/static" "$WORK/static-before"
if ! PATH="$WORK/bin:$PATH" setup && diff -r "$WORK/static-before" "$STUB_STATE/static" >>"$WORK/log"; then
    pass "a listing of the static files that fails stops the run and removes none"
else
    fail "a listing of the static files that fails stops the run and removes none"
fi

fresh
printf 'id: it\nlabel: Italiano\ndirection: ltr\nis_default: true\nweight: -5\n' >"$STUB_STATE/languages/language.it.yml"
printf 'id: en\nlabel: Inglese\ndirection: ltr\nis_default: false\nweight: 7\n' >"$STUB_STATE/languages/language.en.yml"
cp -R "$STUB_STATE/languages" "$WORK/languages"
if setup && diff -r "$WORK/languages" "$STUB_STATE/languages" >>"$WORK/log" && ! grep -q ' network ' "$STUB_STATE/imports"; then
    pass "a network that has both languages keeps them as they are, in its own order"
else
    fail "a network that has both languages keeps them as they are, in its own order"
fi

fresh
printf 'id: de\nlabel: Deutsch\ndirection: ltr\nis_default: false\nweight: 40\n' >"$STUB_STATE/languages/language.de.yml"
if setup && grep -qx 'weight: 41' "$STUB_STATE/languages/language.it.yml" && grep -qx 'weight: 40' "$STUB_STATE/languages/language.de.yml"; then
    pass "Italian goes after every language the network has"
else
    fail "Italian goes after every language the network has"
fi

fresh
mkdir -p "$STUB_STATE/site/trovato-rs"; echo mallory >"$STUB_STATE/site/trovato-rs/owner"; touch "$STUB_STATE/site/trovato-rs/domains"
state >"$WORK/before"
if ! setup && state | diff "$WORK/before" - >/dev/null && grep -q 'operator does not own it' "$WORK/log"; then
    pass "a site of that name another user owns is refused with nothing changed"
else
    fail "a site of that name another user owns is refused with nothing changed"
fi

fresh
rm "$STUB_STATE"/role/trovato-rs/*; touch "$STUB_STATE/role/trovato-rs/anonymous user" "$STUB_STATE/role/trovato-rs/authenticated user" "$STUB_STATE/old_roles"
if ! setup && [ "$(cat "$STUB_STATE/role/trovato-rs/anonymous user")" = "access site-wide contact form" ] && [ ! -e "$STUB_STATE/role/trovato-rs/anonymous" ]; then
    pass "kernel 0.107.0's names of the two visitor roles are used where it runs"
else
    fail "kernel 0.107.0's names of the two visitor roles are used where it runs"
fi
if [ "$(tail -n 1 "$WORK/log")" = "setup.sh: done, except for: theme static files" ] &&
    grep -q '/site/docs trovato-rs ' "$STUB_STATE/imports" && [ -f "$STUB_STATE/on/trovato-rs/trovato_search" ]; then
    pass "a kernel without the theme or the static file command still loads the rest, and says what is left out"
else
    fail "a kernel without the theme or the static file command still loads the rest, and says what is left out"
fi

fresh
touch "$STUB_STATE/no_theme"
if ! setup && [ "$(tail -n 1 "$WORK/log")" = "setup.sh: done, except for: theme" ] && [ -d "$STUB_STATE/static/trovato-rs" ]; then
    pass "an install without the theme still loads the rest, and says so"
else
    fail "an install without the theme still loads the rest, and says so"
fi

fresh
mkdir "$STUB_STATE/held"; touch "$STUB_STATE/held/gather_query.trovato_site.news_listing.yml"
if setup && [ "$(ls "$STUB_STATE/imported/retired")" = gather_query.trovato_site.news_listing.yml ] &&
    ! grep -q '^ *feed:' "$STUB_STATE/imported/retired/gather_query.trovato_site.news_listing.yml" &&
    [ "$(grep -n '/retired trovato-rs' "$STUB_STATE/imports" | cut -d: -f1)" -lt "$(grep -n '/site trovato-rs' "$STUB_STATE/imports" | cut -d: -f1)" ]; then
    pass "a gather left by the site's old plugin gives up its feed before the config that needs it"
else
    fail "a gather left by the site's old plugin gives up its feed before the config that needs it"
fi

fresh
mkdir "$STUB_STATE/held"
for link in "gone docs 1785542400" "owners docs 1790000000" "main main 1785542400"; do
    read -r id menu created <<<"$link"
    printf 'id: %s\nmenu_name: %s\nhidden: false\ncreated: %s\n' "$id" "$menu" "$created" >"$STUB_STATE/held/menu_link.$id.yml"
done
if setup && grep -qx 'hidden: true' "$STUB_STATE/imported/site/menu_link.gone.yml" &&
    [ ! -e "$STUB_STATE/imported/site/menu_link.owners.yml" ] && [ ! -e "$STUB_STATE/imported/site/menu_link.main.yml" ]; then
    pass "a docs page the site no longer has loses its link, and the owner's own links stay"
else
    fail "a docs page the site no longer has loses its link, and the owner's own links stay"
fi

# A site given the theme's language switcher before the theme named its
# languages. switcher <config as an export writes it>.
switcher() {
    fresh
    mkdir "$STUB_STATE/held"
    printf 'id: sw\nmachine_name: language_switcher\nlabel: Languages\nregion: header\ntile_type: language_switcher\n%s\nvisibility: {}\nweight: 0\n' "$1" >"$STUB_STATE/held/tile.sw.yml"
    # Another tile of the owner's, never touched.
    printf 'id: own\nmachine_name: mine\ntile_type: language_switcher\nconfig: {}\nvisibility: {}\n' >"$STUB_STATE/held/tile.own.yml"
}
switcher 'config: {}'
sed 's/^config: {}$/config:\n  languages:\n  - en\n  - it/' "$STUB_STATE/held/tile.sw.yml" >"$WORK/chosen"
if setup && [ "$(ls "$STUB_STATE/imported/tiles")" = tile.sw.yml ] && diff "$WORK/chosen" "$STUB_STATE/imported/tiles/tile.sw.yml" >>"$WORK/log" &&
    grep -q '/tiles trovato-rs ' "$STUB_STATE/imports"; then
    pass "a language switcher with no choice of languages gets English and Italian"
else
    fail "a language switcher with no choice of languages gets English and Italian"
fi
cp "$STUB_STATE/imported/tiles/tile.sw.yml" "$STUB_STATE/held/"
: >"$STUB_STATE/imports"
if setup && ! grep -q '/tiles ' "$STUB_STATE/imports"; then
    pass "a second run leaves the language switcher as it is"
else
    fail "a second run leaves the language switcher as it is"
fi
kept=1
for choice in $'config:\n  languages:\n  - it\n  - de' $'config:\n  languages: []' $'config:\n  note: x\n  languages:\n  - de'; do
    switcher "$choice"
    setup && ! grep -q '/tiles ' "$STUB_STATE/imports" || kept=0
done
if [ "$kept" = 1 ]; then
    pass "languages the owner chose, every one included, are kept"
else
    fail "languages the owner chose, every one included, are kept"
fi

fresh
touch "$STUB_STATE/fail_policy"
if ! setup && [ "$(cat "$STUB_STATE/plugin/trovato_search")" = disabled ]; then
    pass "a policy that cannot be stored leaves the plugin disabled, not required"
else
    fail "a policy that cannot be stored leaves the plugin disabled, not required"
fi
rm "$STUB_STATE/fail_policy"
if setup && [ "$(cat "$STUB_STATE/plugin/trovato_search")" = enabled ] && [ -f "$STUB_STATE/on/trovato-rs/trovato_search" ]; then
    pass "the next run enables the disabled plugin once it is operator assigned"
else
    fail "the next run enables the disabled plugin once it is operator assigned"
fi

fresh
echo enabled >"$STUB_STATE/plugin/trovato_search"; echo trovato_search >"$STUB_STATE/not_on_disk"
if ! setup && grep -q 'trovato_search is not on this install' "$WORK/log" && [ ! -e "$STUB_STATE/policy/trovato_search" ]; then
    pass "a plugin whose module is not on disk is not assigned"
else
    fail "a plugin whose module is not on disk is not assigned"
fi

fresh
echo enabled >"$STUB_STATE/plugin/trovato_search"; echo trovato_search >"$STUB_STATE/refused"
if ! setup && grep -q 'trovato_search is not on this install' "$WORK/log" && [ ! -e "$STUB_STATE/policy/trovato_search" ]; then
    pass "a plugin the server refused is not assigned"
else
    fail "a plugin the server refused is not assigned"
fi

fresh
echo changed >"$SITE/config/item_type.news.yml"
if ! setup && grep -q 'with config/ and static/ unchanged' "$WORK/log" && [ ! -d "$STUB_STATE/site/trovato-rs" ]; then
    pass "a checkout whose config differs from the pinned commit is refused before any change"
else
    fail "a checkout whose config differs from the pinned commit is refused before any change"
fi
git -C "$SITE" checkout -q -- config
echo changed >"$SITE/static/art/icon.svg"
if ! setup && grep -q 'with config/ and static/ unchanged' "$WORK/log" && [ ! -d "$STUB_STATE/site/trovato-rs" ]; then
    pass "a checkout whose static files differ from the pinned commit is refused before any change"
else
    fail "a checkout whose static files differ from the pinned commit is refused before any change"
fi
git -C "$SITE" checkout -q -- static

if [ "$FAILS" -ne 0 ]; then
    echo "$FAILS failed"
    exit 1
fi
echo "setup tests passed"
