#!/usr/bin/env bash
# Load a hosted network's content into its running site, from this checkout
# (README, A hosted network): the network's own front page (its config and
# pictures), then optionally trovato.rs as a site of the network. Everything
# runs inside the site's server pod with `kubectl -n <site> exec`; nothing is
# built or mounted, and no secret is created.
#
#   deploy/aws/scripts/load-network.sh <site>
#   deploy/aws/scripts/load-network.sh <site> --trovato-rs <trovato-site checkout> <owner>
#
# 1. deploy/network-site, staged in /tmp of the server by a tar pipe:
#    `trovato config import` of its config/ (the page, its theme and colours,
#    menu and footer), then `trovato site static import` of its static/, so the
#    network's files under /static/ are exactly the ones there. The Basic Page
#    that was the front page before is deleted, if the site still has it.
# 2. With --trovato-rs: deploy/hosted/sites/trovato-rs/setup.sh, with
#    TROVATO_EXEC set to the same prefix. The site's owner is a new account
#    of the site, made by `site create` with no password; the command that
#    sets one is printed at the end. The network's own administrator is made
#    by `trovato install` (README, A hosted network), not by this script.
#
# Safe to run again: what is stored as the files say is counted as unchanged
# and left alone. trovato.rs is a stock site: every plugin it runs is in
# the kernel image, and the rest is config. A plugin the image does not carry
# is reported at the end.
# Needs kubectl and a site that add-site.sh has deployed.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need kubectl tar

usage="usage: $0 <site> [--trovato-rs <trovato-site checkout> <owner>]"
site="${1:-}"
[[ -n "$site" ]] || die "$usage"
shift
checkout="" owner=""
if [[ $# -gt 0 ]]; then
    [[ "$1" == --trovato-rs && $# -eq 3 ]] || die "$usage"
    checkout="$2" owner="$3"
    [[ -d "$checkout" ]] || die "$checkout is not a directory"
fi
check_site "$site"
REPO="$(cd "$AWS_DIR/../.." && pwd)"
CONTENT="$REPO/deploy/network-site"
[[ -d "$CONTENT/config" && -d "$CONTENT/static" ]] || die "no config/ and static/ in $CONTENT"
site_has "$site" deployment || die "$site has no servers yet: run add-site.sh first"

# Every call runs in one pod, chosen once: the staged directory is in that
# pod's /tmp, so a rollout or a second replica must not split the work.
pod="$(kubectl -n "$site" get pods -l app.kubernetes.io/name=trovato --field-selector=status.phase=Running -o 'jsonpath={.items[0].metadata.name}')"
[[ -n "$pod" ]] || die "$site has no running server pod"
# The prefix that runs a program in that pod (-i: stdin reaches it, which the
# tar pipes need). The binary is where the image keeps it, in the working
# directory.
exec_prefix=(kubectl -n "$site" exec -i "pod/$pod" --)
# What a child process runs: the same, with the context kubectl() adds above.
child_prefix="kubectl --context $KUBE_CONTEXT -n $site exec -i pod/$pod --"
BIN="./trovato"

echo "== the network's front page"
stage="$("${exec_prefix[@]}" mktemp -d)"
[[ -n "$stage" ]] || die "could not make a directory in the server"
# lib.sh's exit trap removes the local private directory: keep that.
trap 'rm -rf "$PRIVATE_DIR"; "${exec_prefix[@]}" rm -rf "$stage" || true' EXIT
tar -C "$CONTENT" -cf - config static | "${exec_prefix[@]}" tar -C "$stage" -xf -
"${exec_prefix[@]}" "$BIN" config import "$stage/config" --skip-unchanged
"${exec_prefix[@]}" "$BIN" site static import default "$stage/static"

# The front page was a Basic Page of this id until it became a landing page,
# which is another item (an import never changes an item's type). `/hosting`
# and `/` name the new one now, so the old one goes. The id in --after is the
# one before it: the listing holds the old page or nothing with its id.
old_page=0193a5a0-0b44-7000-8000-000000000001
held="$("${exec_prefix[@]}" "$BIN" site item list default --type page --after 0193a5a0-0b44-7000-8000-000000000000 --limit 1 </dev/null)"
if [[ "$held" == "$old_page"$'\t'* ]]; then
    "${exec_prefix[@]}" "$BIN" item delete "$old_page" </dev/null
fi

[[ -n "$checkout" ]] || {
    echo "load-network.sh: the network's front page is loaded"
    exit 0
}

echo "== trovato.rs"
# setup.sh exits 1 for what it could not load (a plugin the image lacks, a
# config file refused) and also for an early stop (a wrong checkout, another
# owner): its last line says which.
# Its stderr is shown and kept through a pipeline, not a process
# substitution: the shell waits for every command of a pipeline, so the tee
# has written all of setup.err before it is read below (wait does not wait
# for a process substitution in every bash). With pipefail, the pipeline's
# status is setup's.
status=0
{ TROVATO_EXEC="$child_prefix" TROVATO_BIN="$BIN" \
    bash "${SETUP_SCRIPT:-$REPO/deploy/hosted/sites/trovato-rs/setup.sh}" "$checkout" "$owner" 2>&1 1>&3 3>&- |
    tee "$PRIVATE_DIR/setup.err" >&2 3>&-; } 3>&1 || status=$?
if [[ "$status" -ne 0 ]]; then
    if grep -q '^setup.sh: done, except for' "$PRIVATE_DIR/setup.err"; then
        echo "load-network.sh: setup.sh finished all it could; the plugins and config it lists above are incomplete" >&2
    else
        echo "load-network.sh: setup.sh stopped early with status $status; the site was not fully set up (see above)" >&2
    fi
    exit "$status"
fi
echo "load-network.sh: done."
echo "The site's owner '$owner' is a new account of the site, with no password. Set one (typed here, not shown), then restart the servers, so they load the plugins and config that changed:"
# shellcheck disable=SC2016 # the single quotes keep $PW literal: the owner runs this text
printf '  read -rs -p "Password: " PW; echo; printf "%%s\n" "$PW" | kubectl --context %s -n %s exec -i deploy/trovato -- %s user reset-password %s --site trovato-rs; unset PW\n' "$KUBE_CONTEXT" "$site" "$BIN" "$owner"
echo "  kubectl --context $KUBE_CONTEXT -n $site rollout restart deployment/trovato"
