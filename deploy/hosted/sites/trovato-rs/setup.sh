#!/usr/bin/env bash
# Move trovato.rs onto a hosted network as the site `trovato-rs`, in the order
# its own docs/DEPLOY.md uses: the site, its plugins, its config, its
# documentation, then its static files. The site is stock Trovato: every plugin it runs is in the
# kernel image, and everything else is config. A rerun changes nothing. It
# creates no secret: the owner is a new account of the site, with no password,
# and a site another user owns is refused.
#
#   deploy/hosted/sites/trovato-rs/setup.sh <trovato-site checkout> <owner>
#
# The checkout must be trovato-site at PINNED_REV below, with its config and
# static files unchanged. TROVATO_EXEC is the command prefix that runs a program where the
# install's `trovato` runs (default `env`: here); TROVATO_BIN the binary
# there. hosted.env.example has both. The site's look is the theme
# `trovato_rs` of that install's THEMES_DIR, offered to this site alone. Restart the server afterwards, so it
# loads a newly enabled plugin and reads the imported gathers and menus.
set -euo pipefail

# The trovato-site commit this script and STATUS.md were checked against. To
# move it: check the new commit's config, plugin list (its scripts/run.sh) and
# docs/DEPLOY.md against what is done here, run this on a local network, and
# update STATUS.md. TROVATO_SITE_REV overrides it (test-setup.sh).
PINNED_REV="${TROVATO_SITE_REV:-ecca4c93c60613f0241b55c2cdd9ff8369df5a50}"

SITE="${1:?usage: setup.sh <trovato-site checkout> <owner>}"
OWNER="${2:?usage: setup.sh <trovato-site checkout> <owner>}"
read -r -a EXEC <<<"${TROVATO_EXEC:-env}"
BIN="${TROVATO_BIN:-trovato}"
HERE="$(cd "$(dirname "$0")" && pwd)"
SITE_MACHINE=trovato-rs
THEME=trovato_rs
# The in tree plugins the standalone site enables (its scripts/run.sh).
PLUGINS="trovato_blog trovato_seo trovato_search trovato_contact trovato_scheduled_publishing
trovato_redirects trovato_comments trovato_spam trovato_media trovato_image_styles"
# Files that change an item type the network owns (moderation on both, a photo
# field on `page`). A site import refuses the whole directory over them, so
# they stay out and the site inherits the network's types; STATUS.md says what
# that loses. gather_query.blog_listing.yml is of that kind too, and is loaded
# under a name of the site's own instead (below).
NETWORK_HELD=(item_type.blog.yml item_type.page.yml)
INCOMPLETE=""

run() {
    echo "+ trovato $*" >&2
    "${EXEC[@]}" "$BIN" "$@" </dev/null
}

# accept <pattern> <command...>: run it; a failure whose output matches the
# pattern means the state is already there.
accept() {
    local pattern=$1 out
    shift
    if out=$(run "$@" 2>&1); then
        echo "$out"
    elif grep -qE "$pattern" <<<"$out"; then
        echo "unchanged: $(grep -E "$pattern" <<<"$out" | head -n 1)"
    else
        echo "$out" >&2
        return 1
    fi
}

# The plugin's status in the install's plugin list: enabled, disabled or not
# installed; missing when PLUGINS_DIR holds no such plugin (a row whose module
# is not on disk, or was refused, counts as missing).
PLUGIN_LIST=$(run plugin list 2>/dev/null)
plugin_status() {
    case " $(awk -v p="$1" '$1 == p' <<<"$PLUGIN_LIST") " in
        *"(not on disk)"* | *"(not loaded"*) echo missing ;;
        *" not installed "*) echo "not installed" ;;
        *" enabled "*) echo enabled ;;
        *" disabled "*) echo disabled ;;
        *) echo missing ;;
    esac
}

[ "$(git -C "$SITE" rev-parse HEAD 2>/dev/null)" = "$PINNED_REV" ] && [ -z "$(git -C "$SITE" status --porcelain -- config static)" ] || {
    echo "setup.sh: $SITE must be a trovato-site checkout at $PINNED_REV with config/ and static/ unchanged" >&2
    exit 1
}

echo "== the site"
accept "a site named $SITE_MACHINE already exists$" site create "$SITE_MACHINE" --owner "$OWNER" --domain trovato.rs
run site member list "$SITE_MACHINE" | awk -F'\t' -v o="$OWNER" '$1 == o && $3 == "owner" { found = 1 } END { exit !found }' || {
    echo "setup.sh: the site $SITE_MACHINE exists and $OWNER does not own it: nothing changed" >&2
    exit 1
}
for domain in trovato.rs www.trovato.rs; do
    accept "$domain is already a domain of $SITE_MACHINE$" site domain add "$SITE_MACHINE" "$domain"
done
# The address the site's own links name: its canonical links, sitemap, feeds and
# mail. trovato-rs.<BASE_DOMAIN> keeps answering.
run site domain primary "$SITE_MACHINE" trovato.rs

echo "== the site's plugins"
# A plugin the install does not run yet (trovato_search, trovato_contact and
# trovato_spam are off on a new install) is made `operator_assigned` as it is
# enabled, so it runs on this site and on no other, the network's own included.
# One the install already runs keeps the policy the operator gave it.
for plugin in $PLUGINS; do
    status=$(plugin_status "$plugin")
    if [ "$status" = missing ]; then
        echo "$plugin is not on this install's PLUGINS_DIR or does not load (trovato plugin list says why)" >&2
        INCOMPLETE="$INCOMPLETE $plugin"
        continue
    fi
    if [ "$status" != enabled ]; then
        # Until the policy is stored, a plugin enabled for the install counts
        # as `required` on every site: should this step stop, it is disabled
        # again.
        trap 'run plugin disable "$plugin"' EXIT
        trap 'exit 130' INT TERM
        if [ "$status" = "not installed" ]; then
            run plugin install "$plugin"
        fi
        run plugin policy "$plugin" operator_assigned
        trap - EXIT INT TERM
        if [ "$status" = disabled ]; then
            run plugin enable "$plugin"
        fi
    fi
    accept "$plugin is required: it runs on every site" site plugin enable "$SITE_MACHINE" "$plugin"
done

echo "== the contact form is open to visitors"
# trovato_contact's migration grants this to the network's two built in roles.
# A site's own copies of them are made when the site is created, so a plugin
# enabled after that leaves the site's visitors refused at /contact. Kernel
# 0.107.0 names the two roles "anonymous user" and "authenticated user", and
# has no `site role list`; later kernels name them "anonymous" and
# "authenticated". The wrong name would add a role nobody holds.
roles=("anonymous user" "authenticated user")
if run site role list "$SITE_MACHINE" anonymous >/dev/null 2>&1; then
    roles=(anonymous authenticated)
fi
for role in "${roles[@]}"; do
    run site role add "$SITE_MACHINE" "$role" --permission "access site-wide contact form"
done

echo "== config: the languages the network lacks, then the site's config and docs"
# Config import reads a directory where trovato runs, and does not recurse: the
# set is put together here, in WORK, and sent there, to STAGE.
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
STAGE=$("${EXEC[@]}" mktemp -d)
[ -n "$STAGE" ] || { echo "setup.sh: could not make a directory beside trovato" >&2; exit 1; }
trap 'rm -rf "$WORK"; "${EXEC[@]}" rm -rf "$STAGE"' EXIT
mkdir "$WORK/network" "$WORK/retired" "$WORK/tiles"
cp -R "$SITE/config" "$WORK/site"
# The languages are the network's, shared by every site on it: the site import
# skips them with a warning. One the network has stays exactly as it is, its
# place in the order included; one it lacks is added after them all.
run config export "$STAGE/languages" >/dev/null
held=$("${EXEC[@]}" ls "$STAGE/languages" </dev/null)
# shellcheck disable=SC2016 # the single quotes keep $1 for the server's shell
last=$("${EXEC[@]}" sh -c 'cat "$1"/language.*.yml' sh "$STAGE/languages" </dev/null |
    awk '/^weight: / && (!seen || $2 > last) { last = $2 + 0; seen = 1 } END { if (seen) print last }')
[ -n "$last" ] || { echo "setup.sh: could not read the network's languages" >&2; exit 1; }
for file in "$WORK"/site/language.*.yml; do
    ! grep -qxF "${file##*/}" <<<"$held" || continue
    last=$((last + 1))
    sed -E "s/^weight: .*/weight: $last/; s/^is_default: .*/is_default: false/" "$file" >"$WORK/network/${file##*/}"
    grep -qx "weight: $last" "$WORK/network/${file##*/}" || { echo "setup.sh: ${file##*/} has no weight" >&2; exit 1; }
done
# config/ beside this script holds what the standalone site gets from its
# installer and from a plugin migration rather than from its own config.
cp "$HERE"/config/*.yml "$WORK/site/"
(cd "$WORK/site" && rm "${NETWORK_HELD[@]}")

# rewrite <file> <pattern the result must have> <command...>: replace a staged
# file by the command's output, and stop if the site's file no longer has the
# shape the command expects.
rewrite() {
    local file="$WORK/site/$1" pattern=$2
    shift 2
    "$@" "$file" >"$WORK/rewritten"
    grep -qE "$pattern" "$WORK/rewritten" || { echo "setup.sh: $file is not as expected: $pattern" >&2; exit 1; }
    mv "$WORK/rewritten" "$file"
}
# The blog listing, with the site's text and feed, under the site's own name.
rewrite gather_query.blog_listing.yml '^query_id: site\.blog_listing$' sed 's/^query_id: blog_listing$/query_id: site.blog_listing/'
mv "$WORK/site/gather_query.blog_listing.yml" "$WORK/site/gather_query.site.blog_listing.yml"
# The front page's two fields are bare strings of HTML, which the site's own
# template prints as they are and a stock template prints escaped, as text.
# Give them the text format the site's documentation has, in both languages.
FRONT=0193b000-0000-7000-8000-000000000001
# shellcheck disable=SC2016 # $0 is awk's
rewrite "item.$FRONT.yml" '^    format: full_html$' awk '
    /^  (body|proof): \|$/ { sub(/ \|$/, ""); print; print "    format: full_html"; print "    value: |"; inside = 1; next }
    inside && /^ ? ?[^ ]/ { inside = 0 }
    inside && NF { print "  " $0; next }
    { print }'
rewrite "item_translation.$FRONT.it.yml" '"proof": \{"format": "full_html"' \
    sed -E 's/^    "(body|proof)": (".*")(,?)$/    "\1": {"format": "full_html", "value": \2}\3/'
# The network's `page` has no photo field, and a value its type does not have
# is printed as the bare id. The photo is a static file instead (below), which
# the theme places on that page (STATUS.md).
rewrite item.0193b000-0003-7000-8000-000000000009.yml '^  body:' sed '/^  field_photo: /d'

# An alias with no `changed` is stamped with the time of the
# import, so every run would write it again. Give it the date the site's config
# has throughout.
for file in "$WORK"/site/url_alias.*.yml "$WORK"/site/docs/url_alias.*.yml; do
    grep -q "^changed:" "$file" || printf "\nchanged: 1785542400\n" >>"$file"
done

# The `docs` menu, which the theme draws as the tree, the pager and the order
# of the documentation, and the site has none of: a link for each section, in
# the order of the documentation, and under it one for each of its pages. A
# page's link has the page's own id, and a section's its place, so a rerun
# writes the same links. A section has no page: its address is its place on
# /learn, which the pager steps over since it is no page of the site.
docs_link() { # <id> <path> <title> <parent> <weight>
    printf 'id: %s\nmenu_name: docs\npath: %s\ntitle: %s\nparent_id: %s\nweight: %s\n' "$@"
    printf 'hidden: false\nplugin: core\nstage_id: 0193a5a0-0000-7000-8000-000000000001\ncreated: 1785542400\nchanged: 1785542400\n'
}
docs=("$WORK"/site/docs/item.*.yml)
pages=${#docs[@]}
[ -e "${docs[0]}" ] || { docs=(/dev/null); pages=0; } # a site with no documentation
awk '
    FNR == 1 { flush(); id = weight = key = section = title = "" }
    /^id: / { id = $2; gsub(/\047|"/, "", id) }
    /^title: / { title = substr($0, 8) }
    /^  weight: / { weight = $2 }
    /^  section_key: / { key = $2 }
    /^  section: / { section = substr($0, 12) }
    function flush() { if (id != "" && weight != "" && key != "") print weight "\t" id "\t" key "\t" section "\t" title }
    END { flush() }' "${docs[@]}" </dev/null | sort -n >"$WORK/docs-order"
[ "$(wc -l <"$WORK/docs-order")" -eq "$pages" ] ||
    { echo "setup.sh: a documentation page has no weight or section" >&2; exit 1; }
seen=""
sections=0
while IFS=$'\t' read -r weight id key section title; do
    alias=$(awk -v source="/item/$id" '/^alias: / { a = $2 } /^source: / { if ($2 == source) print a }' "$WORK"/site/docs/url_alias.*.yml)
    [ -n "$alias" ] || { echo "setup.sh: the documentation page $id has no address" >&2; exit 1; }
    if [ "$key" != "$seen" ]; then
        seen=$key
        sections=$((sections + 1))
        parent=$(printf '0193b000-0005-7000-8000-0000000001%02d' "$sections")
        docs_link "$parent" "'#$key'" "$section" null "$weight" >"$WORK/site/menu_link.$parent.yml"
    fi
    docs_link "$id" "$alias" "$title" "$parent" "$weight" >"$WORK/site/menu_link.$id.yml"
done <"$WORK/docs-order"

# A site loaded before trovato-site dropped its plugin holds gathers
# under the plugin's name. One still claims the news feed's path, which
# refuses the whole import. No command deletes a gather, so each one the site
# has is replaced by an empty one with no feed and no address; the site's
# owner may delete them at /admin/gather.
run config export "$STAGE/held" --site "$SITE_MACHINE" >/dev/null
held=$("${EXEC[@]}" ls "$STAGE/held" </dev/null)
# A docs page or section the site no longer has would keep its link. No command
# deletes one, so a link this script wrote before (its fixed `created` tells it
# from one the owner added) and writes no more is hidden.
for file in $(grep '^menu_link\.' <<<"$held" || true); do
    [ ! -e "$WORK/site/$file" ] || continue
    "${EXEC[@]}" cat "$STAGE/held/$file" </dev/null >"$WORK/held-link"
    if grep -qx 'menu_name: docs' "$WORK/held-link" && grep -qx 'created: 1785542400' "$WORK/held-link"; then
        sed 's/^hidden: false$/hidden: true/' "$WORK/held-link" >"$WORK/site/$file"
    fi
done
# The theme's language switcher shows English and Italian, the site's two
# languages of the network's many. A theme places its tiles once, so a site
# given the tile before the theme said so has no `languages` in its config:
# give it the two. A list that is there, an empty one (every language)
# included, is the owner's choice and stays.
for file in $(grep '^tile\.' <<<"$held" || true); do
    "${EXEC[@]}" cat "$STAGE/held/$file" </dev/null >"$WORK/held-tile"
    grep -qx 'machine_name: language_switcher' "$WORK/held-tile" || continue
    grep -qx 'tile_type: language_switcher' "$WORK/held-tile" || continue
    ! awk '/^[^ ]/ { config = /^config:/ } config && /^  languages:/ { found = 1 } END { exit !found }' "$WORK/held-tile" || continue
    awk '/^config:( \{\})?$/ { print "config:\n  languages:\n  - en\n  - it"; next } { print }' "$WORK/held-tile" >"$WORK/tiles/$file"
    grep -qx '  - it' "$WORK/tiles/$file" || { echo "setup.sh: $file has a config of an unknown shape" >&2; exit 1; }
done
for file in $(grep '^gather_query\.trovato_site\.' <<<"$held" || true); do
    query=${file#gather_query.trovato_site.}
    query=${query%.yml}
    cat >"$WORK/retired/$file" <<EOF
query_id: trovato_site.$query
label: Retired
description: Replaced by site.$query. Safe to delete.
definition:
  base_table: item
  item_type: front_page
  fields: []
  filters:
  - {field: status, operator: equals, value: 0, exposed: false, exposed_label: null}
  sorts: []
  relationships: []
  includes: {}
  stage_aware: true
display:
  format: list
  items_per_page: 1
  pager: {enabled: false, style: full, show_count: false}
  empty_text: null
  header: null
  footer: null
  canonical_url: null
plugin: core
EOF
done

# The site's static files, those a site can have. Its stylesheets, scripts and
# fonts stay out: the theme `trovato_rs` has its own. So does art/inline/,
# markup its templates include.
mkdir "$WORK/static"
# A command of its own, so a listing that fails stops here: the import removes
# what the directory does not hold.
git -C "$SITE" ls-files -z -- static >"$WORK/static-files"
while IFS= read -r -d '' file; do
    case "$file" in
        static/css/* | static/js/* | static/fonts/* | static/art/inline/*) continue ;;
        *.svg | *.png | *.jpg | *.jpeg | *.gif | *.webp | *.avif | *.ico | *.pdf | *.md | *.txt) ;;
        *) continue ;;
    esac
    mkdir -p "$WORK/$(dirname "$file")"
    cp "$SITE/$file" "$WORK/$file"
done <"$WORK/static-files"
photo=config/files/jeremy-andrews.jpg
if [ -e "$SITE/$photo" ]; then
    mkdir -p "$WORK/static/photos"
    cp "$SITE/$photo" "$WORK/static/photos/"
fi

tar -C "$WORK" -cf - network retired tiles site static | "${EXEC[@]}" tar -C "$STAGE" -xf -
if [ -n "$(ls "$WORK/network")" ]; then
    run config import "$STAGE/network"
fi
if [ -n "$(ls "$WORK/retired")" ]; then
    run config import "$STAGE/retired" --site "$SITE_MACHINE"
fi
if [ -n "$(ls "$WORK/tiles")" ]; then
    run config import "$STAGE/tiles" --site "$SITE_MACHINE" || INCOMPLETE="$INCOMPLETE language switcher"
fi
# An import that stops on one file is reported at the end; the docs still load.
run config import "$STAGE/site" --site "$SITE_MACHINE" || INCOMPLETE="$INCOMPLETE config"
run config import "$STAGE/site/docs" --site "$SITE_MACHINE" || INCOMPLETE="$INCOMPLETE config/docs"

echo "== the site's theme"
# Offered to this site alone, then chosen, which places the theme's tiles the
# first time. After the config, whose languages and menus those tiles show.
if run theme offer --help >/dev/null 2>&1; then
    { run theme offer "$THEME" "$SITE_MACHINE" && run theme set trovato.rs "$THEME"; } || INCOMPLETE="$INCOMPLETE theme"
else
    echo "this kernel has no \`trovato theme offer\`: the site keeps the theme it has" >&2
    INCOMPLETE="$INCOMPLETE theme"
fi

echo "== the site's static files"
if run site static --help >/dev/null 2>&1; then
    run site static import "$SITE_MACHINE" "$STAGE/static" || INCOMPLETE="$INCOMPLETE static files"
else
    echo "this kernel has no \`trovato site static\`: files under /static/ stay out" >&2
    INCOMPLETE="$INCOMPLETE static files"
fi

if [ -n "$INCOMPLETE" ]; then
    echo "setup.sh: done, except for:$INCOMPLETE" >&2
    exit 1
fi
echo "setup.sh: done"
