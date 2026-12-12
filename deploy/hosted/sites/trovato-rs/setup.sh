#!/usr/bin/env bash
# Move trovato.rs onto a hosted network as the blog `trovato-rs`, in the
# standalone site's order: the blog, its plugins, the network's languages,
# then the site's config and its documentation into the blog. A rerun changes
# no blog, domain or plugin state. It creates no user and no secret: the owner must already exist.
#
#   deploy/hosted/sites/trovato-rs/setup.sh <trovato-site checkout> <owner>
#
# The checkout is trovato-site at the SHA deploy/hosted/catalogue.toml pins,
# whose plugin build-catalogue.sh put on the install's PLUGINS_DIR. TROVATO_EXEC
# is the command prefix that runs a program where the install's `trovato` runs
# (default `env`: here); TROVATO_BIN the binary there. hosted.env.example has both.
# Restart the server afterwards so it loads a newly installed plugin.
set -euo pipefail

SITE="${1:?usage: setup.sh <trovato-site checkout> <owner>}"
OWNER="${2:?usage: setup.sh <trovato-site checkout> <owner>}"
read -r -a EXEC <<<"${TROVATO_EXEC:-env}"
BIN="${TROVATO_BIN:-trovato}"
BLOG=trovato-rs
STAGE=/tmp/trovato-rs-setup
# The in tree plugins the standalone site enables (its scripts/run.sh).
PLUGINS="trovato_blog trovato_seo trovato_search trovato_contact trovato_scheduled_publishing
trovato_redirects trovato_comments trovato_spam trovato_media trovato_image_styles"
# Files that change a definition the network owns (moderation and a photo field
# on `page` and `blog`, a feed on `blog_listing`). A blog import refuses the
# whole directory over them, so they stay out and the blog inherits the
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

# The plugin's status in `trovato plugin list`: enabled, disabled or not
# installed; missing when the install's PLUGINS_DIR holds no such plugin.
plugin_status() {
    case " $(run plugin list 2>/dev/null | awk -v p="$1" '$1 == p') " in
        *" not installed "*) echo "not installed" ;;
        *" enabled "*) echo enabled ;;
        *" disabled "*) echo disabled ;;
        *) echo missing ;;
    esac
}

[ -f "$SITE/plugins/trovato_site/trovato_site.info.toml" ] || {
    echo "setup.sh: $SITE is not a trovato-site checkout" >&2
    exit 1
}

echo "== the blog"
accept "a blog named $BLOG already exists$" blog create "$BLOG" --owner "$OWNER" --domain trovato.rs
for domain in trovato.rs www.trovato.rs; do
    accept "$domain is already a domain of $BLOG$" blog domain add "$BLOG" "$domain"
done

echo "== trovato_site: operator assigned, on $BLOG only"
status=$(plugin_status trovato_site)
if [ "$status" = missing ]; then
    echo "trovato_site is not on this install's PLUGINS_DIR or does not load (trovato plugin list says why): not assigned" >&2
    INCOMPLETE="$INCOMPLETE trovato_site"
else
    # Installed and made operator assigned before the server restarts and
    # loads it, so no blog ever runs it as `required`; if the policy cannot
    # be set, it is disabled again rather than left `required`.
    if [ "$status" = "not installed" ]; then
        run plugin install trovato_site
    fi
    run plugin policy trovato_site operator_assigned || {
        run plugin disable trovato_site
        exit 1
    }
    run blog plugin enable "$BLOG" trovato_site
fi

echo "== the site's in tree plugins"
for plugin in $PLUGINS; do
    status=$(plugin_status "$plugin")
    if [ "$status" != enabled ]; then
        echo "$plugin is $status on this install: the operator enables it for the network (trovato plugin enable $plugin)" >&2
        INCOMPLETE="$INCOMPLETE $plugin"
        continue
    fi
    accept "$plugin is required: it runs on every blog" blog plugin enable "$BLOG" "$plugin"
done

echo "== config: the network's languages, then the blog's config and docs"
# Config import reads a directory where trovato runs, and does not recurse. The
# languages are the network's: the blog import skips them with a warning.
tar -C "$SITE/config" -cf - . |
    "${EXEC[@]}" sh -c "rm -rf $STAGE && mkdir -p $STAGE/site $STAGE/network && tar -C $STAGE/site -xf - && cp $STAGE/site/language.*.yml $STAGE/network/ && cd $STAGE/site && rm $NETWORK_HELD"
run config import "$STAGE/network"
# An import that stops on one file keeps what it wrote before it; the docs
# still load.
run config import "$STAGE/site" --blog "$BLOG" || INCOMPLETE="$INCOMPLETE config"
run config import "$STAGE/site/docs" --blog "$BLOG" || INCOMPLETE="$INCOMPLETE config/docs"
"${EXEC[@]}" rm -rf "$STAGE"

if [ -n "$INCOMPLETE" ]; then
    echo "setup.sh: done, except for:$INCOMPLETE" >&2
    exit 1
fi
echo "setup.sh: done"
