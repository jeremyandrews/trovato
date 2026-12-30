#!/usr/bin/env bash
# shellcheck disable=SC2015,SC2016 # `A && ok || bad`: ok never fails; single quotes hold literal placeholders
# Prove render-site.sh against the fixture of `tofu output` (testdata/): a site
# without `hosted` renders byte for byte what it always did (testdata/golden),
# a hosted site renders the network's settings and its cron, and a host list
# with a wildcard and apexes from two zones renders one ingress rule per host,
# and a site mails through Postmark, or over SES when its entry in
# mail-transport.json says so; its plugin overrides come from
# plugin-overrides.json, and its servers have the memory that is live.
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
# (f) a site with no entry mails through Postmark too: the servers name the
# plugin and read its token from their Secret, which takes it from the
# install's mail secret, and nothing is left of SES (its host, its credentials,
# its port).
plain="$WORK/plain/trovato-rs"
has "a site without an entry mails through Postmark" "$plain/30-config.yaml" '  SLOT_MAIL_TRANSPORT: "plugin:trovato_mail_postmark"'
has "and keeps its From address" "$plain/30-config.yaml" '  SMTP_FROM_EMAIL: "noreply@trovato.rs"'
lacks "and has no SMTP host" "$plain/30-config.yaml" "SMTP_HOST"
lacks "and no SMTP credential" "$plain/20-secrets.yaml" "smtp_"
has "its Secret holds the Postmark token as the plugin's variable" "$plain/20-secrets.yaml" '        TROVATO_SECRET_VARIABLE_PLUGIN_TROVATO_MAIL_POSTMARK_SERVER_TOKEN_VALUE: "{{ .postmark_server_token }}"'
if awk '/secretKey: postmark_server_token/ { k = NR } k && NR == k + 2 && /key: trovato\/shared\/mail$/ { s = 1 } k && NR == k + 3 && /property: postmark_server_token$/ { p = 1 } END { exit !(s && p) }' "$plain/20-secrets.yaml"; then
    ok "taken from the install's mail secret"
else
    bad "the Postmark token does not come from trovato/shared/mail"
fi
if awk '/envFrom:/ { e = 1 } e && /secretRef:/ { s = NR } s && NR == s + 1 && /name: trovato$/ { found = 1 } END { exit !found }' "$plain/50-deployment.yaml"; then
    ok "the servers read that Secret"
else
    bad "the Deployment does not read the Secret trovato"
fi
has "the pods reach Postmark's API over HTTPS" "$plain/90-network-policy.yaml" '        - port: 443'
lacks "and no SMTP port is open" "$plain/90-network-policy.yaml" "port: 587"
mailjob="$plain/mail-job.yaml.template"
if [[ -f "$mailjob" ]]; then
    ok "a job sets the plugin up"
    if awk '/- name: SLOT_MAIL_TRANSPORT/ { n = NR } n && NR == n + 1 && /value: builtin/ { found = 1 } END { exit !found }' "$mailjob"; then ok "and starts before the plugin is enabled"; else bad "the mail job names the plugin it is there to enable"; fi
else
    bad "no mail-job.yaml.template: nothing enables the plugin before the servers start"
fi
# SES, only where an entry asks for it and the install has it on.
ses="$(jq '.smtp_user_name = "trovato-ses-smtp"' "$HERE/testdata/install-output.json")"
# route <json> <dir> <site> <install output>: render with this routes file.
route() {
    printf '%s' "$1" >"$WORK/routes.json"
    MAIL_ROUTES="$WORK/routes.json" INSTALL_JSON="$4" SITES_DIR="$2" \
        bash "$HERE/render-site.sh" "$3" "111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/$3@$DIGEST" >"$WORK/route.out" 2>&1
}
off="$(cat "$HERE/testdata/install-output.json")"
if route '{"trovato-rs":"builtin"}' "$WORK/noses" trovato-rs "$off"; then bad "builtin renders with SES off"; else ok "builtin is refused while SES is off"; fi
if grep -q 'trovato-rs mails over SES (builtin), which is off here: set ses_enabled = true' "$WORK/route.out"; then ok "and says what to do"; else bad "it does not say what to do: $(cat "$WORK/route.out")"; fi
route '{"trovato-rs":"builtin"}' "$WORK/ses" trovato-rs "$ses"
sesd="$WORK/ses/trovato-rs"
has "builtin mails over SES" "$sesd/30-config.yaml" '  SMTP_HOST: "email-smtp.eu-south-1.amazonaws.com"'
has "with its credentials" "$sesd/20-secrets.yaml" '        SMTP_USERNAME: "{{ .smtp_username }}"'
has "and its port open" "$sesd/90-network-policy.yaml" '        - port: 587'
lacks "and no Postmark token" "$sesd/20-secrets.yaml" "postmark"
[[ ! -e "$sesd/mail-job.yaml.template" ]] && ok "and no job for the plugin" || bad "a site on SES has the Postmark job"
route '{"network":"plugin:trovato_mail_postmark,builtin"}' "$WORK/chain" network "$ses"
chain="$WORK/chain/network/30-config.yaml"
has "a chain is set as written" "$chain" '  SLOT_MAIL_TRANSPORT: "plugin:trovato_mail_postmark,builtin"'
has "and builtin in it keeps the SMTP host" "$chain" '  SMTP_HOST: "email-smtp.eu-south-1.amazonaws.com"'
if route '{"network":"postmark"}' "$WORK/badroute" network "$ses"; then bad "a route that names no provider is taken"; else ok "a route that names no provider is refused"; fi
# (g) the plugin overrides: `network` has an entry in the committed
# plugin-overrides.json, so a render keeps the travel site's trovato_groups,
# and the committed manifest says what a render writes; a site with no entry
# has no PLUGIN_OVERRIDES at all.
has "network names its plugin override" "$config" '  PLUGIN_OVERRIDES: "trovato_groups"'
[[ "$(grep -c '^  PLUGIN_OVERRIDES:' "$config")" == 1 ]] && ok "PLUGIN_OVERRIDES is set once" || bad "PLUGIN_OVERRIDES is not set once"
override_lines() { grep -A4 -E '^  # Plugins the image of this site' "$1"; }
if override_lines "$config" >/dev/null && diff <(override_lines "$HERE/../sites/network/30-config.yaml") <(override_lines "$config") >"$WORK/diff"; then
    ok "the committed network manifest has the override a render writes"
else
    bad "the committed network manifest and a render differ in the override"; sed 's/^/     /' "$WORK/diff"
fi
lacks "nothing in the committed manifest is kept by hand" "$HERE/../sites/network/30-config.yaml" "by hand"
lacks "a site with no entry has no override" "$plain/30-config.yaml" "PLUGIN_OVERRIDES"
# overrides <json> <dir> <site>: render with this overrides file.
overrides() {
    printf '%s' "$1" >"$WORK/overrides.json"
    PLUGIN_OVERRIDES_FILE="$WORK/overrides.json" INSTALL_JSON="$off" SITES_DIR="$2" \
        bash "$HERE/render-site.sh" "$3" "111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/$3@$DIGEST" >"$WORK/route.out" 2>&1
}
overrides '{"trovato-rs":"trovato_blog,ritrovo_importer"}' "$WORK/over" trovato-rs
has "a plain site with an entry names its overrides" "$WORK/over/trovato-rs/30-config.yaml" '  PLUGIN_OVERRIDES: "trovato_blog,ritrovo_importer"'
if diff <(grep -v -e 'PLUGIN_OVERRIDES' -e '^  # ' "$WORK/over/trovato-rs/30-config.yaml") <(grep -v '^  # ' "$plain/30-config.yaml") >/dev/null; then
    ok "and nothing else of it changes"
else bad "an override changed more than its line"; fi
if overrides '{"trovato-rs":"trovato groups"}' "$WORK/badover" trovato-rs; then bad "an override that is not plugin names is taken"; else ok "an override that is not plugin names is refused"; fi
if overrides '{"trovato-rs":["trovato_groups"]}' "$WORK/badover" trovato-rs; then bad "an override as a list is taken"; else ok "an override written as a list is refused"; fi
# A file that is empty, or an entry that is null, false or empty, stops the
# render before anything is written, rather than drop the override; a file
# with no entry for the site renders it with none.
for bad_file in '' '   ' '[]' '{"network": null}' '{"network": false}' '{"network": ""}' '{"a": "x"} {"network": "trovato_groups"}'; do
    rm -rf "$WORK/badover"
    if overrides "$bad_file" "$WORK/badover" network; then bad "an overrides file of '$bad_file' is taken"
    elif [[ -e "$WORK/badover/network/30-config.yaml" ]]; then bad "an overrides file of '$bad_file' wrote the config"
    else ok "an overrides file of '$bad_file' stops the render before it writes"; fi
done
overrides '{"trovato-rs": "trovato_blog"}' "$WORK/noentry" network && ok "a file with no entry for the site renders it" || bad "a file with no entry for the site"
lacks "and with no override" "$WORK/noentry/network/30-config.yaml" "PLUGIN_OVERRIDES"
if PLUGIN_OVERRIDES_FILE="$WORK/absent.json" INSTALL_JSON="$off" SITES_DIR="$WORK/absent" \
    bash "$HERE/render-site.sh" network "111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/network@$DIGEST" >"$WORK/route.out" 2>&1; then
    bad "a render with no overrides file goes on"
else ok "a render with no overrides file stops, rather than drop an override"; fi
# (h) the servers' memory: the limit that is live, a request a warm server
# holds, in a render and in the committed network manifest alike.
resources() { grep -A5 -E '^          resources:$' "$1"; }
for d in "$net" "$plain"; do
    deployment="$d/50-deployment.yaml"
    has "$(basename "$d"): the servers' memory limit is 1536Mi" "$deployment" '              memory: 1536Mi'
    has "$(basename "$d"): their memory request is 768Mi" "$deployment" '              memory: 768Mi'
done
if diff <(resources "$HERE/../sites/network/50-deployment.yaml") <(resources "$net/50-deployment.yaml") >"$WORK/diff"; then
    ok "the committed network Deployment has the resources a render writes"
else
    bad "the committed network Deployment and a render differ in resources"; sed 's/^/     /' "$WORK/diff"
fi
# Rendering a plain site into a directory that held a hosted one's cron removes it.
mkdir -p "$WORK/stale/trovato-rs" && echo stale >"$WORK/stale/trovato-rs/85-cron.yaml"
render trovato-rs "$WORK/stale"
[[ ! -e "$WORK/stale/trovato-rs/85-cron.yaml" ]] && ok "a stale cron manifest is removed" || bad "a stale cron manifest stayed"

echo
if [[ "$FAILS" -ne 0 ]]; then echo "$FAILS check(s) failed"; exit 1; fi
echo "render-site.sh: all checks passed"
