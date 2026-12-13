#!/usr/bin/env bash
# Load a hosted network's content into its running site, from this checkout
# (README, A hosted network): the network's landing config, then optionally
# trovato.rs as a blog of the network. Everything runs inside the site's
# server with `kubectl -n <site> exec deploy/trovato --`; nothing is built
# or mounted, and no user or secret is created.
#
#   deploy/aws/scripts/load-network.sh <site>
#   deploy/aws/scripts/load-network.sh <site> --trovato-rs <trovato-site checkout> <owner>
#
# 1. `trovato config import` of deploy/network-site/config, staged in /tmp of
#    the server by a tar pipe.
# 2. With --trovato-rs: deploy/hosted/sites/trovato-rs/setup.sh, with
#    TROVATO_EXEC set to the same prefix. The owner must exist already; if
#    not, the command that creates them is printed and the script stops.
#
# Safe to run again. A plugin the image does not carry (trovato_site) is
# reported at the end, not built: PLUGINS_DIR on AWS is the image's catalogue.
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
CONFIG="$REPO/deploy/network-site/config"
[[ -d "$CONFIG" ]] || die "no $CONFIG"
site_has "$site" deployment || die "$site has no servers yet: run add-site.sh first"

# The prefix that runs a program in the site's server (-i: stdin reaches it,
# which the tar pipes and the user's password need). The binary is where the
# image keeps it, in the working directory.
exec_prefix=(kubectl -n "$site" exec -i deploy/trovato --)
# What a child process runs: the same, with the context kubectl() adds above.
child_prefix="kubectl --context $KUBE_CONTEXT -n $site exec -i deploy/trovato --"
BIN="./trovato"

echo "== the network's config"
stage="$("${exec_prefix[@]}" mktemp -d)"
[[ -n "$stage" ]] || die "could not make a directory in the server"
trap '"${exec_prefix[@]}" rm -rf "$stage" || true' EXIT
tar -C "$CONFIG" -cf - . | "${exec_prefix[@]}" tar -C "$stage" -xf -
"${exec_prefix[@]}" "$BIN" config import "$stage"

[[ -n "$owner" ]] || {
    echo "load-network.sh: the network's config is loaded"
    exit 0
}

echo "== the owner"
if ! "${exec_prefix[@]}" "$BIN" user roles "$owner" >/dev/null 2>&1; then
    echo "load-network.sh: the user '$owner' does not exist on the network, and this script makes no user. Create them (the password is read from stdin), then run this again:" >&2
    echo "  $child_prefix $BIN user create $owner --mail <address> --role administrator" >&2
    exit 1
fi

echo "== trovato.rs"
# setup.sh reports what the image lacks and exits 1 for it; that is not a
# failure of this script, which lists it.
status=0
TROVATO_EXEC="$child_prefix" TROVATO_BIN="$BIN" \
    bash "${SETUP_SCRIPT:-$REPO/deploy/hosted/sites/trovato-rs/setup.sh}" "$checkout" "$owner" || status=$?
if [[ "$status" -ne 0 ]]; then
    echo "load-network.sh: everything else is done, but setup.sh stopped with status $status (above: the plugins and config it lists as incomplete)" >&2
    exit "$status"
fi
echo "load-network.sh: done. Restart the servers to load a newly installed plugin: kubectl --context $KUBE_CONTEXT -n $site rollout restart deployment/trovato"
