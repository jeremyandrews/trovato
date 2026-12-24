#!/usr/bin/env bash
# shellcheck disable=SC2015,SC2016 # `A && ok || bad`: ok never fails; single quotes hold literal placeholders
# Prove render-site.sh against the fixture of `tofu output` (testdata/): a site
# without `hosted` renders byte for byte what it always did (testdata/golden),
# a hosted site renders the network's settings and its cron, and a host list
# with a wildcard and apexes from two zones renders one ingress rule per host,
# and a site with an entry in mail-transport.json mails through that plugin.
# No tofu, no cluster. Run by scripts/ci-infra-check.sh.
#
#   deploy/aws/scripts/test-render-site.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILS=0
DIGEST="sha256:$(printf '0%.0s' $(seq 64))"

ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }
# has <label> <file> <fixed line>
has() { if grep -qxF -- "$3" "$2"; then ok "$1"; else bad "$1: '$3' not in $2"; fi; }
lacks() { if grep -qF -- "$3" "$2"; then bad "$1: '$3' is in $2"; else ok "$1"; fi; }

render() {
    local site="$1" dir="$2"
    INSTALL_JSON="$(cat "$HERE/testdata/install-output.json")" SITES_DIR="$dir" \
        bash "$HERE/render-site.sh" "$site" "111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/$site@$DIGEST" >/dev/null
}

# (d) a site without `hosted`: the same bytes as before the switch existed.
render trovato-rs "$WORK/plain"
if diff -r "$HERE/testdata/golden/trovato-rs" "$WORK/plain/trovato-rs" >"$WORK/diff"; then
    ok "a site without hosted renders byte for byte as before"
else
    bad "a site without hosted changed"; sed 's/^/     /' "$WORK/diff"
fi
[[ ! -e "$WORK/plain/trovato-rs/85-cron.yaml" ]] && ok "and has no CronJob" || bad "a site without hosted has a CronJob"

render network "$WORK/hosted"
net="$WORK/hosted/network"
# (a) the settings
for line in '  TENANT_RESOLUTION_METHOD: "host"' '  NETWORK_HOST: "trovato.site"' '  BASE_DOMAIN: "trovato.site"' \
    '  SITE_URL: "https://trovato.site"' '  SMTP_FROM_EMAIL: "network@trovato.site"'; do
    has "hosted config: ${line#  }" "$net/30-config.yaml" "$line"
done
[[ "$(grep -c '^  SITE_URL:' "$net/30-config.yaml")" == 1 ]] && ok "SITE_URL is set once" || bad "SITE_URL is set more than once"
# (b) the CronJob
cron="$net/85-cron.yaml"
if [[ -f "$cron" ]]; then
    has "cron schedule is every minute" "$cron" '  schedule: "* * * * *"'
    has "cron does not overlap" "$cron" '  concurrencyPolicy: Forbid'
    if grep -qF -- 'Host: trovato.site' "$cron" && grep -qF -- 'http://trovato.network.svc/cron/$CRON_KEY' "$cron"; then
        ok "cron posts to the service with the network's Host"
    else
        bad "cron command has the wrong Host or URL"
    fi
    grep -qF 'key: CRON_KEY' "$cron" && ok "cron reads CRON_KEY from the site's secret" || bad "cron does not read CRON_KEY"
    grep -q 'kind: NetworkPolicy' "$cron" && ok "cron has its network policy" || bad "cron has no network policy"
    grep -qF "trovato/network@$DIGEST" "$cron" && ok "cron runs the site's image" || bad "cron image is not the site's"
else
    bad "a hosted site renders no 85-cron.yaml"
fi
# (c) one ingress rule per host; the wildcard is quoted (an unquoted * is a YAML alias)
for host in 'trovato.site' '"*.trovato.site"' 'example.org' 'www.example.org'; do
    has "ingress rule for $host" "$net/70-ingress.yaml" "    - host: $host"
done
[[ "$(grep -c '^    - host: ' "$net/70-ingress.yaml")" == 4 ]] && ok "four hosts, four rules" || bad "not one rule per host"
has "the ingress names the site's certificate" "$net/70-ingress.yaml" '    alb.ingress.kubernetes.io/certificate-arn: arn:aws:acm:eu-south-1:111122223333:certificate/11111111-1111-1111-1111-111111111111'
# Nothing unfilled, and every file parses as YAML where a parser exists.
if grep -n '\${[A-Z_]*}' "$net"/*.yaml; then bad "a placeholder was left unfilled"; else ok "no placeholder left unfilled"; fi
if command -v yq >/dev/null 2>&1; then
    for f in "$net"/*.yaml; do yq e '.' "$f" >/dev/null 2>&1 && ok "parses: $(basename "$f")" || bad "does not parse: $f"; done
fi
# (e) the mail route: `network` has an entry in the committed mail-transport.json,
# so no render brings back SES, which has no SMTP endpoint in its region.
config="$net/30-config.yaml"
has "network mails through the plugin" "$config" '  SLOT_MAIL_TRANSPORT: "plugin:trovato_mail_postmark"'
for key in SMTP_HOST SMTP_PORT SMTP_ENCRYPTION; do lacks "network has no $key" "$config" "$key:"; done
# The committed manifest is what a render writes, as far as mail goes.
mail_lines() { grep -E '^  (SMTP|SLOT_MAIL)_' "$1"; }
if diff <(mail_lines "$HERE/../sites/network/30-config.yaml") <(mail_lines "$config") >"$WORK/diff"; then
    ok "the committed network manifest has the mail settings a render writes"
else
    bad "the committed network manifest and a render differ in mail"; sed 's/^/     /' "$WORK/diff"
fi
# route <json> <dir>: render network with this routes file.
route() { printf '%s' "$1" >"$WORK/routes.json"; MAIL_ROUTES="$WORK/routes.json" render network "$2" 2>/dev/null; }
route '{}' "$WORK/noroute"
none="$WORK/noroute/network/30-config.yaml"
has "a hosted site without an entry keeps SES" "$none" '  SMTP_HOST: "email-smtp.eu-south-1.amazonaws.com"'
lacks "and starts without any plugin" "$none" "SLOT_MAIL_TRANSPORT"
route '{"network":"plugin:trovato_mail_postmark,builtin"}' "$WORK/chain"
chain="$WORK/chain/network/30-config.yaml"
has "a chain is set as written" "$chain" '  SLOT_MAIL_TRANSPORT: "plugin:trovato_mail_postmark,builtin"'
has "and builtin in it keeps the SMTP host" "$chain" '  SMTP_HOST: "email-smtp.eu-south-1.amazonaws.com"'
if route '{"network":"postmark"}' "$WORK/badroute"; then bad "a route that names no provider is taken"; else ok "a route that names no provider is refused"; fi
# Rendering a plain site into a directory that held a hosted one's cron removes it.
mkdir -p "$WORK/stale/trovato-rs" && echo stale >"$WORK/stale/trovato-rs/85-cron.yaml"
render trovato-rs "$WORK/stale"
[[ ! -e "$WORK/stale/trovato-rs/85-cron.yaml" ]] && ok "a stale cron manifest is removed" || bad "a stale cron manifest stayed"

echo
if [[ "$FAILS" -ne 0 ]]; then echo "$FAILS check(s) failed"; exit 1; fi
echo "render-site.sh: all checks passed"
