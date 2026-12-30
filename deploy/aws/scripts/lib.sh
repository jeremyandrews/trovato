# Shared by the scripts in deploy/aws/scripts. Sourced, not run.
# shellcheck disable=SC2034 # the variables are for the scripts that source this
#
# TROVATO_ENV names the environment directory (default eu-south-1-prod);
# every script works on deploy/aws/envs/$TROVATO_ENV and deploy/aws/sites/.

set -euo pipefail

AWS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TROVATO_ENV="${TROVATO_ENV:-eu-south-1-prod}"
ENV_DIR="$AWS_DIR/envs/$TROVATO_ENV"
SITES_DIR="${SITES_DIR:-$AWS_DIR/sites}"
STATE_VARS="$AWS_DIR/state.tfvars"
# The kubectl context of this environment's cluster (platform.sh names it
# after the cluster): every kubectl call below goes to it, never to whatever
# context happens to be current, so working in scratch cannot touch
# production. Set KUBE_CONTEXT to use another name (a break-glass kubeconfig).
if [[ "$TROVATO_ENV" == "scratch" ]]; then
    KUBE_CONTEXT="${KUBE_CONTEXT:-trovato-scratch}"
else
    KUBE_CONTEXT="${KUBE_CONTEXT:-trovato}"
fi
kubectl() {
    command kubectl --context "$KUBE_CONTEXT" "$@"
}

# Files holding a secret live in one directory only this user can read,
# removed when the script exits for any reason (an error, Ctrl-C, a kill).
PRIVATE_DIR="$(umask 077 && mktemp -d "${TMPDIR:-/tmp}/trovato.XXXXXX")"
trap 'rm -rf "$PRIVATE_DIR"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

die() {
    echo "error: $*" >&2
    exit 1
}

need() {
    for tool in "$@"; do
        command -v "$tool" >/dev/null 2>&1 || die "$tool is needed (README, Before you start)"
    done
}

# A site's machine name, checked the way modules/site checks it.
check_site() {
    [[ "$1" =~ ^[a-z][a-z0-9-]{1,18}[a-z0-9]$ ]] || die "'$1' is not a site name: 3 to 20 of a-z, 0-9 and -, starting with a letter"
    case "$1" in
        default | dba | drill | observability | shared | external-secrets | trovato-dba | trovato-drill | trovato-observability | trovato-break-glass | release | builder | ops | kube-* | eks-* | amazon-* | aws-*)
            die "'$1' is a name the platform uses itself (modules/site)" ;;
        # The site is also its database's name: never one Postgres or RDS has.
        postgres | template0 | template1 | rdsadmin)
            die "'$1' is a database PostgreSQL or RDS has itself (modules/site)" ;;
    esac
    # deploy/aws/sites/<site> is shared by every environment: a scratch site
    # with a production site's name would overwrite its committed manifests.
    # Scratch has the one site, `scratch` (not committed); production never
    # takes that name.
    if [[ "$TROVATO_ENV" == scratch && "$1" != scratch ]]; then
        die "scratch's only site is 'scratch' (deploy/aws/sites/ is shared with production)"
    elif [[ "$TROVATO_ENV" != scratch && "$1" == scratch ]]; then
        die "'scratch' is the scratch environment's site"
    fi
}

# `tofu output -json install` once per run (reads the state: needs AWS).
# The backend is configured from the state variables, which OpenTofu
# evaluates on every command, so output needs them as init does.
install_json() {
    if [[ -z "${INSTALL_JSON:-}" ]]; then
        INSTALL_JSON="$(tofu -chdir="$ENV_DIR" output -var-file="$STATE_VARS" -json install)"
    fi
    printf '%s' "$INSTALL_JSON"
}

# Fill ${NAME} in a template from the environment; nothing else is touched.
render() {
    awk '{
        out = ""
        rest = $0
        while (match(rest, /\$\{[A-Z_]+\}/)) {
            name = substr(rest, RSTART + 2, RLENGTH - 3)
            if (!(name in ENVIRON)) { print "unset: " name > "/dev/stderr"; exit 1 }
            out = out substr(rest, 1, RSTART - 1) ENVIRON[name]
            rest = substr(rest, RSTART + RLENGTH)
        }
        print out rest
    }' "$1"
}

# Wait for a Job to finish: 0 when it completed, 1 when it failed.
wait_job() {
    local ns="$1" job="$2" limit="${3:-900}" waited=0 state
    while (( waited < limit )); do
        state="$(kubectl -n "$ns" get job "$job" -o jsonpath='{range .status.conditions[?(@.status=="True")]}{.type} {end}')"
        case "$state" in
            *Complete*) return 0 ;;
            *Failed*) kubectl -n "$ns" logs "job/$job" --tail=50 >&2 || true; return 1 ;;
        esac
        sleep 5
        waited=$((waited + 5))
    done
    echo "job $job did not finish in ${limit}s" >&2
    return 1
}

# A pod template that is a site's server in all but serving, from the live
# Deployment's JSON on stdin: the servers' image, settings, Secret, service
# account, volumes and security settings, the trovato container alone, with
# no probe, port or hook. Labelled <component>, never `server`, so neither
# the Service, the autoscaler, the disruption budget nor the zone spread,
# which all select app.kubernetes.io/component=server, counts it; and with no
# zone spread of its own. Its own resources: a command is a kernel of its own,
# so it takes its memory from this pod's limit, never from a server's.
# Prints {metadata, spec}; the caller wraps it and sets the command.
# replay-erasures.sh makes a Job of it, work-pod.sh a pod.
offline_pod() { # offline_pod <component> < deployment JSON
    [[ "$1" =~ ^[a-z]+$ && "$1" != server ]] || die "offline_pod: '$1' is not a component other than server"
    jq --arg component "$1" '{
        metadata: {labels: {"app.kubernetes.io/name": "trovato", "app.kubernetes.io/component": $component}},
        spec: (.spec.template.spec | del(.topologySpreadConstraints) | .restartPolicy = "Never"
            | .containers |= map(select(.name == "trovato") | del(.livenessProbe, .readinessProbe, .startupProbe, .lifecycle, .ports)
                | .resources = {requests: {cpu: "250m", memory: "512Mi"}, limits: {memory: "1Gi"}}))}'
}

# Run one trovato command from an image, as the migrate Job runs, and print what
# it says. kubectl alone, so it also works with the break-glass file, which can
# read no registry.
ask_image() { # ask_image <site> <image> <job name> <arguments, as JSON strings>
    local site="$1" image="$2" digest="${2##*@sha256:}" command="[\"./trovato\", $4]" job manifest
    job="$3-${digest:0:12}"
    manifest="$(IMAGE="$image" RELEASE="${digest:0:12}" render "$SITES_DIR/$site/migrate-job.yaml.template" |
        sed -E -e "s/^  name: migrate-.*/  name: $job/" -e "s#^( *command: ).*#\1$command#" -e 's/^( *backoffLimit: ).*/\10/')"
    # Never run the template's own command, which migrates.
    grep -qF "command: $command" <<<"$manifest" || die "no command to replace in $SITES_DIR/$site/migrate-job.yaml.template"
    kubectl -n "$site" delete job "$job" --ignore-not-found --wait=true >/dev/null || return 1
    kubectl apply -f - <<<"$manifest" >/dev/null || return 1
    wait_job "$site" "$job" 900 || return 1
    kubectl -n "$site" logs "job/$job"
}

# The release number of an image, from its own `trovato --version`.
image_release() { # image_release <site> <image>
    local says
    says="$(ask_image "$1" "$2" version '"--version"')" || return 1
    [[ "${says##* }" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || return 1
    echo "${says##* }"
}

# The RDS certificate authorities for this region, as ConfigMap rds-ca in
# namespace $1, so Postgres connections verify the server (sslmode=verify-full).
rds_ca_configmap() {
    local ns="$1" region pem
    region="$(install_json | jq -r .region)"
    pem="$PRIVATE_DIR/rds-ca.pem"
    curl -fsS "https://truststore.pki.rds.amazonaws.com/$region/$region-bundle.pem" -o "$pem"
    grep -q "BEGIN CERTIFICATE" "$pem" || die "the RDS CA bundle for $region did not download"
    kubectl -n "$ns" create configmap rds-ca --from-file=ca.pem="$pem" --dry-run=client -o yaml | kubectl apply -f -
    rm -f "$pem"
}

# Write a JSON value to a Secrets Manager secret through a file in
# PRIVATE_DIR, so it never appears in a process list or shell history.
put_secret() {
    local name="$1" value="$2" file
    file="$PRIVATE_DIR/secret"
    printf '%s' "$value" >"$file"
    # Removed whether or not the call succeeds.
    if ! aws secretsmanager put-secret-value --secret-id "$name" --secret-string "file://$file" >/dev/null; then
        rm -f "$file"
        die "could not write $name"
    fi
    rm -f "$file"
}

# Whether a secret has a value yet (tofu creates them empty). An AWS error
# ends the script: taken for "no value", it would make the caller write a
# new value over the one in use.
has_value() {
    local versions
    # shellcheck disable=SC2016 # a JMESPath literal, not a shell expansion
    versions="$(aws secretsmanager describe-secret --secret-id "$1" --query 'length(VersionIdsToStages || `{}`)' --output text)" ||
        die "could not read $1 (no value is written over it)"
    [[ "$versions" != "0" ]]
}

# Whether a site has an object yet (add-site.sh makes them): 0 when it has,
# 1 when Kubernetes says it is not there. Any other error (the cluster
# unreachable, a wrong context, an expired session) ends the script, so it is
# never taken for "not added yet".
site_has() {
    local ns="$1" kind="$2" out
    if out="$(kubectl -n "$ns" get "$kind" trovato -o name 2>&1)"; then
        return 0
    fi
    [[ "$out" == *NotFound* ]] || die "could not ask the cluster about $ns: $out"
    return 1
}

# Whether a site sends any mail over SES. A route that cannot be read ends the
# script: taken for "no", it would cost a site its mail.
mails_over_ses() {
    local route
    route="$(mail_route "$1")" || exit 1
    [[ ",$route," == *,builtin,* ]]
}

# Have a rollout take a site's running servers away zone by zone, the way a zone
# is emptied for a failure: Kubernetes removes the pods of the old release in
# the order of this annotation, lowest first, each once a new one is ready. It
# is an order, not a condition, so a cluster that will not say where the
# servers stand gets the release all the same.
zone_by_zone() { # zone_by_zone <site>
    local pods nodes pod cost
    if pods="$(kubectl -n "$1" get pods -l app.kubernetes.io/name=trovato,app.kubernetes.io/component=server -o json)" &&
        nodes="$(kubectl get nodes -o json)"; then
        while read -r pod cost; do
            [[ -z "$pod" ]] || kubectl -n "$1" annotate pod "$pod" "controller.kubernetes.io/pod-deletion-cost=$cost" --overwrite >/dev/null || true
        done < <(jq -rn --argjson pods "$pods" --argjson nodes "$nodes" '
            ($nodes.items | map({key: .metadata.name, value: .metadata.labels["topology.kubernetes.io/zone"]}) | from_entries) as $zone
            | ([$pods.items[] | $zone[.spec.nodeName // ""] // empty] | unique) as $zones
            | $pods.items[] | $zone[.spec.nodeName // ""] as $z | select($z != null) | "\(.metadata.name) \(($zones | index($z)) * 100)"')
    else
        echo "where $1's servers stand could not be read: they are replaced in any order" >&2
    fi
}

# The restore drill runs the copy from the release that serves. It is no part
# of the release: a cluster without the drills, or a session that may not touch
# them, does the same.
drill_follows() { # drill_follows <site> <image>
    [[ "$(kubectl -n trovato-drill get cronjob restore-drill --ignore-not-found -o jsonpath='{.metadata.labels.trovato\.io/site}' 2>/dev/null)" == "$1" ]] || return 0
    kubectl -n trovato-drill set image cronjob/restore-drill "trovato=$2" || echo "the restore drill still names another release: run setup-drills.sh $1" >&2
}

# A random value safe in a URL, a header and JSON.
random_hex() {
    openssl rand -hex "${1:-32}"
}

# The SES SMTP password for a secret access key in a region: AWS's
# documented derivation (HMAC-SHA256 chain, version byte 4, base64).
# https://docs.aws.amazon.com/ses/latest/dg/smtp-credentials.html
# The key reaches Perl (Digest::SHA, part of every Perl since 5.10) through
# its environment, never a command line, which every user of the machine can
# read; only the derived password is stored.
smtp_password() {
    local out
    # shellcheck disable=SC2016 # Perl's variables, not the shell's.
    out="$(SMTP_KEY="$1" SMTP_REGION="$2" perl -MDigest::SHA=hmac_sha256 -MMIME::Base64 -e '
        my $sig = hmac_sha256("11111111", "AWS4" . $ENV{SMTP_KEY});
        $sig = hmac_sha256($_, $sig) for ($ENV{SMTP_REGION}, "ses", "aws4_request", "SendRawEmail");
        print encode_base64("\x04" . $sig, "");
    ')" || die "could not derive the SMTP password (perl with Digest::SHA is needed)"
    # 33 bytes are 44 characters: anything else is not a password to store.
    [[ "$out" =~ ^[A-Za-z0-9+/]{44}$ ]] || die "could not derive the SMTP password (perl with Digest::SHA is needed)"
    printf '%s' "$out"
}

# Print a secret an operator gives: read_typed <flag> <what> <pattern> [args].
# From the file after the flag, or typed at a prompt that does not show it. An
# argument is refused without being repeated: it would be in the shell's
# history and every process list, and an error is often pasted somewhere.
read_typed() {
    local flag="$1" what="$2" pattern="$3" value=""
    shift 3
    if [[ $# -eq 2 && "$1" == "$flag" ]]; then
        [[ -r "$2" ]] || die "cannot read the file after $flag"
        value="$(tr -d '[:space:]' <"$2")"
    elif [[ $# -ne 0 ]]; then
        die "unknown argument: give $flag <file>, never the token itself, which would stay in the shell's history"
    elif [[ -t 0 ]]; then
        read -rsp "$what: " value
        echo >&2
    else
        die "no terminal to ask for $what: give $flag <file>"
    fi
    [[ "$value" =~ $pattern ]] || die "that is not $what"
    printf '%s' "$value"
}

# The Postmark server token, 8-4-4-4-12 hexadecimal digits.
read_postmark_token() {
    POSTMARK_TOKEN="$(read_typed --postmark-token-file "a Postmark server token (Postmark, the server's API Tokens page)" \
        '^[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$' "$@")" || exit 1
}

# Print a JSON object with fields set and its others kept:
# with_fields <json> <field> <value> [<field> <value>...]. The values reach jq
# through its environment, never a command line.
with_fields() {
    local json="$1"
    shift
    while [[ $# -gt 0 ]]; do
        json="$(FIELD="$1" VALUE="$2" jq -c '. + {(env.FIELD): env.VALUE}' <<<"$json")" || return 1
        shift 2
    done
    printf '%s' "$json"
}

# Set fields of a Secrets Manager secret that holds a JSON object, keeping its
# others: merge_secret <name> <field> <value> [<field> <value>...].
merge_secret() {
    local name="$1" old='{}' merged
    shift
    if has_value "$name"; then
        old="$(aws secretsmanager get-secret-value --secret-id "$name" --query SecretString --output text)" ||
            die "could not read $name (nothing is written over it)"
    fi
    merged="$(with_fields "$old" "$@")" || die "$name does not hold a JSON object"
    put_secret "$name" "$merged"
}

# A site's mail route (README, Mail), as SLOT_MAIL_TRANSPORT takes it:
# Postmark, unless the committed deploy/aws/mail-transport.json has another
# chain of providers for the site. `builtin` in one is SES over SMTP.
mail_route() {
    local routes="${MAIL_ROUTES:-$AWS_DIR/mail-transport.json}" route
    route="$(jq -r --arg s "$1" '.[$s] // "plugin:trovato_mail_postmark"' "$routes")" || die "could not read $routes"
    [[ "$route" =~ ^(builtin|plugin:[a-z0-9_]+)(,(builtin|plugin:[a-z0-9_]+))*$ ]] ||
        die "$1 in $routes must be a chain of providers, such as plugin:trovato_mail_postmark"
    printf '%s' "$route"
}

# The plugins a site's image brings under a name the kernel image keeps for
# its own (a trovato_ name outside /app/plugins), which load only when
# PLUGIN_OVERRIDES names them: from the committed
# deploy/aws/plugin-overrides.json, comma separated, or nothing for a site
# with no entry. A file that cannot be read, is empty or is not one object,
# or an entry that is not a string of names (null, false, ""), ends the
# script: taken for "none", it would cost a site its plugins at the next apply.
plugin_overrides() {
    local file="${PLUGIN_OVERRIDES_FILE:-$AWS_DIR/plugin-overrides.json}" names
    names="$(jq -rs --arg s "$1" 'if length != 1 or (.[0] | type) != "object" then error("not one JSON object")
        elif (.[0] | has($s)) then .[0][$s] | if type == "string" and . != "" then . else error("\($s) is not plugin names") end
        else "" end' "$file")" || die "could not read $file, or it is not one JSON object of plugin names"
    [[ -z "$names" || "$names" =~ ^[a-z][a-z0-9_]*(,[a-z][a-z0-9_]*)*$ ]] ||
        die "$1 in $file must be plugin names, comma separated, such as trovato_groups"
    printf '%s' "$names"
}

# Log docker in to an ECR registry with a config of this run's own, in the
# private directory: nothing is left in the operator's credential store.
ecr_login() { # ecr_login <registry> <region>
    local token
    export DOCKER_CONFIG="$PRIVATE_DIR/docker"
    mkdir -p "$DOCKER_CONFIG"
    if [[ -d "$HOME/.docker/cli-plugins" && ! -e "$DOCKER_CONFIG/cli-plugins" ]]; then
        ln -s "$HOME/.docker/cli-plugins" "$DOCKER_CONFIG/cli-plugins"
    fi
    token="$(aws ecr get-login-password --region "$2")" || die "no ECR login"
    printf '{"auths":{"%s":{"auth":"%s"}}}\n' "$1" "$(printf 'AWS:%s' "$token" | base64 | tr -d '\n')" >"$DOCKER_CONFIG/config.json"
}
