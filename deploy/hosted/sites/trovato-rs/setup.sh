#!/usr/bin/env bash
# Move trovato.rs onto a hosted network as the site `trovato-rs`, in the
# standalone site's order: the site, its plugins, the network's languages,
# then the site's config and its documentation into the site. A rerun changes
# no site, domain or plugin state. It creates no secret: the owner is a new
# account of the site, with no password, and a site another user owns is refused.
#
#   deploy/hosted/sites/trovato-rs/setup.sh <trovato-site checkout> <owner>
#
# The checkout must be trovato-site at the SHA deploy/hosted/catalogue.toml pins
# (CATALOGUE names another file), with its config unchanged; build-catalogue.sh
# put that commit's plugin on the install's PLUGINS_DIR. TROVATO_EXEC
# is the command prefix that runs a program where the install's `trovato` runs
# (default `env`: here); TROVATO_BIN the binary there. hosted.env.example has both.
# Restart the server afterwards so it loads a newly installed plugin.
set -euo pipefail

SITE="${1:?usage: setup.sh <trovato-site checkout> <owner>}"
OWNER="${2:?usage: setup.sh <trovato-site checkout> <owner>}"
read -r -a EXEC <<<"${TROVATO_EXEC:-env}"
BIN="${TROVATO_BIN:-trovato}"
CATALOGUE="${CATALOGUE:-$(cd "$(dirname "$0")/../.." && pwd)/catalogue.toml}"
SITE_MACHINE=trovato-rs
# The in tree plugins the standalone site enables (its scripts/run.sh).
PLUGINS="trovato_blog trovato_seo trovato_search trovato_contact trovato_scheduled_publishing
trovato_redirects trovato_comments trovato_spam trovato_media trovato_image_styles"
# Files that change a definition the network owns (moderation and a photo field
# on `page` and `blog`, a feed on `blog_listing`). A site import refuses the
# whole directory over them, so they stay out and the site inherits the
# network's; STATUS.md lists what that loses.
NETWORK_HELD="item_type.blog.yml item_type.page.yml gather_query.blog_listing.yml"
INCOMPLETE=""

run() {
    echo "+ trovato $*" >&2
    "${EXEC[@]}" "$BIN" "$@"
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
# is not on disk counts as missing).
PLUGIN_LIST=$(run plugin list 2>/dev/null)
plugin_status() {
    case " $(awk -v p="$1" '$1 == p' <<<"$PLUGIN_LIST") " in
        *"(not on disk)"*) echo missing ;;
        *" not installed "*) echo "not installed" ;;
        *" enabled "*) echo enabled ;;
        *" disabled "*) echo disabled ;;
        *) echo missing ;;
    esac
}

pinned=$(awk '/^[ \t]*\[\[plugin\]\]/ { mine = 0 } /^[ \t]*name[ \t]*=[ \t]*"trovato_site"/ { mine = 1 }
    mine && /^[ \t]*rev[ \t]*=/ { gsub(/.*=[ \t]*"|".*/, ""); print }' "$CATALOGUE")
[ "$(git -C "$SITE" rev-parse HEAD 2>/dev/null)" = "$pinned" ] && [ -z "$(git -C "$SITE" status --porcelain -- config)" ] || {
    echo "setup.sh: $SITE must be a trovato-site checkout at $pinned (catalogue.toml) with config/ unchanged" >&2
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

echo "== trovato_site: operator assigned, on $SITE_MACHINE only"
status=$(plugin_status trovato_site)
if [ "$status" = missing ]; then
    echo "trovato_site is not on this install's PLUGINS_DIR or does not load (trovato plugin list says why): not assigned" >&2
    INCOMPLETE="$INCOMPLETE trovato_site"
else
    # Until the policy is stored, a plugin enabled for the install counts as
    # `required` on every site: should this step stop, it is disabled again.
    trap 'run plugin disable trovato_site' EXIT
    trap 'exit 130' INT TERM
    if [ "$status" = "not installed" ]; then
        run plugin install trovato_site
    fi
    run plugin policy trovato_site operator_assigned
    trap - EXIT INT TERM
    if [ "$status" = disabled ]; then
        run plugin enable trovato_site
    fi
    # The network host is the site `default`; another site that was assigned
    # it before cannot be listed from the CLI yet (STATUS.md).
    run site plugin disable default trovato_site
    run site plugin enable "$SITE_MACHINE" trovato_site
fi

echo "== the site's in tree plugins"
for plugin in $PLUGINS; do
    status=$(plugin_status "$plugin")
    if [ "$status" != enabled ]; then
        echo "$plugin is $status on this install: the operator enables it for the network (trovato plugin enable $plugin)" >&2
        INCOMPLETE="$INCOMPLETE $plugin"
        continue
    fi
    accept "$plugin is required: it runs on every site" site plugin enable "$SITE_MACHINE" "$plugin"
done

echo "== config: the network's languages, then the site's config and docs"
# Config import reads a directory where trovato runs, and does not recurse. The
# languages are the network's: the site import skips them with a warning.
STAGE=$("${EXEC[@]}" mktemp -d)
trap '"${EXEC[@]}" rm -rf "$STAGE"' EXIT
tar -C "$SITE/config" -cf - . |
    "${EXEC[@]}" sh -c "mkdir $STAGE/site $STAGE/network && tar -C $STAGE/site -xf - && cp $STAGE/site/language.*.yml $STAGE/network/ && cd $STAGE/site && rm $NETWORK_HELD"
run config import "$STAGE/network"
# An import that stops on one file keeps what it wrote before it; the docs
# still load.
run config import "$STAGE/site" --site "$SITE_MACHINE" || INCOMPLETE="$INCOMPLETE config"
run config import "$STAGE/site/docs" --site "$SITE_MACHINE" || INCOMPLETE="$INCOMPLETE config/docs"

if [ -n "$INCOMPLETE" ]; then
    echo "setup.sh: done, except for:$INCOMPLETE" >&2
    exit 1
fi
echo "setup.sh: done"
