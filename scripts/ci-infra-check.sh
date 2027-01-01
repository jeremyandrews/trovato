#!/usr/bin/env bash
#
# The infrastructure checks (BG16; CI: the Infrastructure job), runnable on a
# laptop with tofu, kubeconform, shellcheck and Docker:
#
#   0. the committed site manifests (deploy/aws/sites/): nothing but
#      manifests, no placeholder left, and kubeconform;
#   1. tofu fmt -check over deploy/aws;
#   2. tofu validate in every environment and in bootstrap (no backend, no
#      credentials: nothing is planned or applied);
#   3. tflint with the AWS ruleset over every environment and module;
#   4. trivy config over deploy/aws: zero findings of any severity; an
#      accepted one is ignored in place with its reason (#trivy:ignore);
#   5. one site's manifests (and its migrate Job and the database step)
#      rendered from a fixture of `tofu output`, and the platform manifests,
#      through kubeconform; then create-site.sql against PostgreSQL 16;
#   6. shellcheck over deploy/aws/scripts, and every tofu call there names
#      the state variables;
#   7. no static AWS key in a workflow, every base image pinned by digest;
#   5b. work-pod.sh against a fake kubectl, and the pod it makes from the
#      committed network Deployment through kubeconform and trivy;
#   8. deploy/hosted: shellcheck, the external plugin catalogue build against
#      fixture plugins, and each site's setup against a stand in CLI.
#
# Every download (tofu init, tflint --init, docker pull) is tried three times
# in all through scripts/ci-retry.sh, and every tofu init shares one provider
# cache; no check is ever tried again (B575at). kubeconform downloads nothing:
# its schemas are in deploy/kubernetes-schemas/ (scripts/kubeconform.sh).
#
#   ./scripts/ci-infra-check.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
AWS="$ROOT/deploy/aws"
TOFU="${TOFU:-tofu}"
TFLINT_IMAGE="ghcr.io/terraform-linters/tflint:v0.66.0@sha256:65b9944a9274c4989492c1d79998c2801664bf8a55fddb4bd3a9e6d73a006ddc"
TRIVY_IMAGE="ghcr.io/aquasecurity/trivy:0.76.2@sha256:8f6bb947dbc528902e11f2f5be52f7b519f6a39d5d148f41166f2040499768fb"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
# shellcheck source=scripts/ci-retry.sh
source "$ROOT/scripts/ci-retry.sh"
# One provider cache for every tofu init here and in the scripts below: with
# the committed lock file, a provider already in it is linked from it, not
# fetched again. Removed with $WORK; a cache of your own is used as it is.
# Those links are why each directory below keeps its .terraform in $WORK
# too (TF_DATA_DIR): left in the checkout, it would point at nothing.
export TF_PLUGIN_CACHE_DIR="${TF_PLUGIN_CACHE_DIR:-$WORK/plugin-cache}"
mkdir -p "$TF_PLUGIN_CACHE_DIR"

step() { echo; echo "== $*"; }

# The files a deploy applies, read as they are committed: rendering a fixture
# says nothing about them. A change to them alone runs no Rust CI
# (docs/testing-ci.md, "Site manifest changes"), so what the guards that walk
# the whole tree there would refuse is refused here too: only manifests, no
# script or Python file (ci-check-bash32.sh, ci-check-no-new-python), and no
# hosted site called by the word site_word_guard_test refuses (that test allows
# more uses of it than this does, and reads this script too, hence the [b]).
# Files git ignores (sites/scratch/) are left out.
# First, because it takes seconds and is what a manifest change can break.
step "the committed site manifests: only manifests, nothing unfilled, kubeconform"
committed=()
while IFS= read -r -d '' f; do
    [ -e "$ROOT/$f" ] || continue
    case "$f" in
        (*.yaml) committed+=("$ROOT/$f") ;;
        (*.yaml.template) ;;
        (*) echo "$f: only .yaml and .yaml.template files belong in deploy/aws/sites/"; exit 1 ;;
    esac
    first=""
    IFS= read -r first <"$ROOT/$f" || true
    case "$first" in ('#!'*) echo "$f: a manifest, not a script"; exit 1 ;; esac
    if { echo "$f"; cat "$ROOT/$f"; } | sed -E 's/trovato[._][b]log//g' | grep -i '[b]log'; then
        echo "$f: a hosted site is called a site (site_word_guard_test)"; exit 1
    fi
done < <(git -C "$ROOT" ls-files -z --cached --others --exclude-standard -- deploy/aws/sites)
[ "${#committed[@]}" -gt 0 ] || { echo "no committed manifest found under deploy/aws/sites/"; exit 1; }
if grep -nE '\$\{[A-Za-z_][A-Za-z0-9_]*\}' "${committed[@]}"; then
    echo "a placeholder was left unfilled in a committed manifest"; exit 1
fi
# The custom resources have no schema in deploy/kubernetes-schemas/: they are
# skipped by kind, by name, so a core kind with a mistyped apiVersion
# still fails instead of being skipped.
SKIP_KINDS=ExternalSecret,SecretStore,NodePool,NodeClass,IngressClassParams
"$ROOT/scripts/kubeconform.sh" -skip "$SKIP_KINDS" "${committed[@]}"

step "the download retry (scripts/ci-retry.sh) against fake commands"
if [ -z "${CI_RETRY_TEST_NESTED:-}" ]; then bash "$ROOT/scripts/ci-retry-test.sh"; fi

step "the offline schema check (scripts/kubeconform.sh)"
if [ -z "${CI_RETRY_TEST_NESTED:-}" ]; then bash "$ROOT/scripts/ci-kubeconform-test.sh"; fi

step "tofu fmt -check"
"$TOFU" -chdir="$AWS" fmt -check -recursive -diff

for dir in bootstrap envs/management envs/log-archive envs/eu-south-1-prod envs/scratch observability; do
    step "tofu validate $dir"
    export TF_DATA_DIR="$WORK/tofu-data/$dir"
    retry "tofu init $dir" "$TOFU" -chdir="$AWS/$dir" init -backend=false -input=false -lockfile=readonly >/dev/null
    "$TOFU" -chdir="$AWS/$dir" validate
done
unset TF_DATA_DIR

step "tflint"
# The image is pulled, and the ruleset downloaded, with the retry; the checks
# themselves run once.
retry "docker pull tflint" docker pull -q "$TFLINT_IMAGE" >/dev/null
cat >"$WORK/tflint.sh" <<'SH'
set -e
. /retry.sh
retry "tflint --init" tflint --init --config /data/.tflint.hcl >/dev/null
status=0
for d in bootstrap envs/* modules/* observability; do
    echo "-- $d"
    tflint --chdir="$d" --config /data/.tflint.hcl || status=1
done
exit $status
SH
docker run --rm -e GITHUB_TOKEN="${GITHUB_TOKEN:-}" -v "$AWS":/data -v "$WORK/tflint.sh":/run.sh:ro \
    -v "$ROOT/scripts/ci-retry.sh":/retry.sh:ro -e RETRY_PAUSE="${RETRY_PAUSE:-2}" \
    -w /data --entrypoint /bin/sh "$TFLINT_IMAGE" /run.sh

# Early, as trivy below reads the pod it makes. JSON, which is YAML too.
step "work-pod.sh against a fake kubectl, and the pod it makes from the committed network Deployment through kubeconform"
mkdir -p "$WORK/work-pod"
WORK_POD_MANIFEST="$WORK/work-pod/work-pod.yaml" bash "$AWS/scripts/test-work-pod.sh"
"$ROOT/scripts/kubeconform.sh" "$WORK/work-pod/work-pod.yaml"

step "trivy config (zero findings)"
retry "docker pull trivy" docker pull -q "$TRIVY_IMAGE" >/dev/null
docker run --rm -v "$AWS":/src:ro -w /src "$TRIVY_IMAGE" config --ignorefile .trivyignore.yaml \
    --severity LOW,MEDIUM,HIGH,CRITICAL --exit-code 1 --skip-dirs '**/.terraform' --skip-dirs '**/testdata/golden' .
# The work pod, against the same accepted findings.
docker run --rm -v "$WORK/work-pod":/src:ro -v "$AWS/.trivyignore.yaml":/trivyignore.yaml:ro -w /src "$TRIVY_IMAGE" config \
    --ignorefile /trivyignore.yaml --severity LOW,MEDIUM,HIGH,CRITICAL --exit-code 1 .

step "kubeconform: one rendered site, its migrate Job, the database step and the platform"
INSTALL_JSON="$(cat "$AWS/scripts/testdata/install-output.json")" SITES_DIR="$WORK/sites" \
    bash "$AWS/scripts/render-site.sh" trovato-rs \
    "111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/trovato-rs@sha256:$(printf '0%.0s' $(seq 64))"
# A hosted site too: its config keys, its CronJob and its wildcard host.
INSTALL_JSON="$(cat "$AWS/scripts/testdata/install-output.json")" SITES_DIR="$WORK/sites" \
    bash "$AWS/scripts/render-site.sh" network \
    "111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/network@sha256:$(printf '0%.0s' $(seq 64))"
site="$WORK/sites/trovato-rs"
# What deploy.sh and add-site.sh fill in at run time, with fixture values.
IMAGE="111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/trovato-rs@sha256:$(printf '0%.0s' $(seq 64))" \
    RELEASE=000000000000 bash -c "source '$AWS/scripts/lib.sh'; render '$site/migrate-job.yaml.template'" >"$site/migrate-job.yaml"
IMAGE="111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/trovato-rs@sha256:$(printf '0%.0s' $(seq 64))" \
    RUN=20261129000000 bash -c "source '$AWS/scripts/lib.sh'; render '$site/mail-job.yaml.template'" >"$site/mail-job.yaml"
export AWS_REGION=eu-south-1 DBA_READER_ROLE=arn:aws:iam::111122223333:role/trovato-dba-reader \
    DB_HOST=trovato.abcdefghijkl.eu-south-1.rds.amazonaws.com DB_MASTER_SECRET_ARN=arn:aws:secretsmanager:eu-south-1:111122223333:secret:rds-db \
    DB_NAME=trovato_rs RUN=20261129000000 SECRET_PREFIX=trovato/trovato-rs SITE=trovato-rs
for f in 00-dba.yaml create-site-job.yaml; do
    bash -c "source '$AWS/scripts/lib.sh'; render '$AWS/kubernetes/dba/$f'" >"$WORK/dba-$f"
done
# The monthly drills, of the hosted site.
IMAGE="111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/network@sha256:$(printf '0%.0s' $(seq 64))" \
    OPS_IMAGE="111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/ops@sha256:$(printf '0%.0s' $(seq 64))" \
    INSTALL_JSON="$(cat "$AWS/scripts/testdata/install-output.json")" SITES_DIR="$WORK/sites" \
    bash "$AWS/scripts/setup-drills.sh" network --render "$WORK/drills"
# The metrics collector, the rule on SecretStores and the break-glass account.
INSTALL_JSON="$(cat "$AWS/scripts/testdata/install-output.json")" bash "$AWS/scripts/setup-observability.sh" --render "$WORK/observability"
for f in secretstore-policy break-glass; do
    ROLE_PREFIX=arn:aws:iam::111122223333:role/trovato-secrets- \
        OPS_IMAGE="111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/ops@sha256:$(printf '0%.0s' $(seq 64))" \
        bash -c "source '$AWS/scripts/lib.sh'; render '$AWS/kubernetes/platform/$f.yaml'" >"$WORK/platform-$f.yaml"
done
# Nothing left unfilled anywhere.
if grep -n '\${[A-Z_]*}' "$site"/*.yaml "$WORK"/sites/network/*.yaml "$WORK"/dba-*.yaml "$WORK"/drills/*.yaml "$WORK"/observability/*.yaml "$WORK"/platform-*.yaml; then
    echo "a placeholder was left unfilled"; exit 1
fi
"$ROOT/scripts/kubeconform.sh" -skip "$SKIP_KINDS" \
    "$site"/*.yaml "$WORK"/sites/network/*.yaml "$WORK"/dba-*.yaml "$WORK"/drills/*.yaml "$WORK"/observability/*.yaml "$WORK"/platform-*.yaml "$AWS"/kubernetes/platform/nodepool.yaml "$AWS"/kubernetes/platform/ingressclass.yaml "$AWS"/kubernetes/platform/nodeclass.yaml

step "render-site.sh: a plain site byte for byte, a hosted site, wildcard and multi zone hosts"
bash "$AWS/scripts/test-render-site.sh"

step "load-network.sh against a fake kubectl"
bash "$AWS/scripts/test-load-network.sh"

step "build-network-image.sh against a fake docker and aws"
bash "$AWS/scripts/test-build-network-image.sh"

step "the drills against a fake aws, kubectl and curl"
bash "$AWS/scripts/test-failover-drill.sh"

step "the alert rules, what they make in Grafana, and the metrics collector"
TOFU="$TOFU" bash "$AWS/scripts/test-observability.sh"

step "the platform's policies and the break-glass token, against an API server"
bash "$AWS/scripts/test-platform-policies.sh"

step "create-site.sql against PostgreSQL 16, as a master that is not a superuser"
bash "$AWS/scripts/test-create-site.sh" | grep -v NOTICE

step "alert event patterns against sample events"
TOFU="$TOFU" bash "$AWS/scripts/test-alert-patterns.sh"

step "plan drift guards: routes, GuardDuty agent settings, rds.force_ssl (mocked plans)"
TOFU="$TOFU" bash "$AWS/scripts/test-plan-drift.sh"

step "shellcheck deploy/aws/scripts"
shellcheck -x -P SCRIPTDIR -s bash "$AWS"/scripts/*.sh "$AWS"/scripts/lib.sh
# The alert topics' key must let EventBridge in with no condition: AWS does
# not support aws:Source* conditions there, and one would stop every alert.
if ! grep -qE 'Sid += "EventBridge"' "$AWS"/modules/alerts/main.tf ||
    awk '/Sid += "EventBridge"/ { inside = 1 } inside && /Condition/ { found = 1 } inside && /^      },?$/ { inside = 0 } END { exit !found }' "$AWS"/modules/alerts/main.tf; then
    echo "modules/alerts: the topic key needs an EventBridge statement, with no Condition" >&2
    exit 1
fi
# A data protection policy on an alert topic can refuse every publish, so
# only an operator may set one (the guardrails) and setting one is watched.
if ! awk '/sid += "KeepTheAlarms"/ { inside = 1 } inside && /"sns:PutDataProtectionPolicy"/ { found = 1 } inside && /^  }$/ { inside = 0 } END { exit !found }' "$AWS"/envs/management/main.tf ||
    ! grep -q '"Unsubscribe", "PutDataProtectionPolicy"' "$AWS"/modules/alerts/main.tf; then
    echo "sns:PutDataProtectionPolicy must be in KeepTheAlarms and in the alerting watch" >&2
    exit 1
fi
# The servers of a site stand in three zones: the zone spread counts three
# zones (minDomains) and refuses to place a server against it, or one zone
# with nodes would take them all.
if ! awk '/topologyKey: topology.kubernetes.io\/zone/ { z = 1 } /minDomains: 3$/ { m = 1 } /whenUnsatisfiable: DoNotSchedule$/ { d = 1 } END { exit !(z && m && d) }' "$AWS"/kubernetes/site/50-deployment.yaml; then
    echo "kubernetes/site/50-deployment.yaml: the zone spread needs minDomains: 3 and DoNotSchedule" >&2
    exit 1
fi
# The admins' access entries name their Identity Center role by its own ARN,
# path included: a role ARN rebuilt without the path names no role.
if ! grep -qE '^ +admin_role_arns += sort\(data\.aws_iam_roles\.admins\.arns\)$' "$AWS"/modules/install/main.tf; then
    echo "modules/install: admin_role_arns must be the roles' own ARNs (data.aws_iam_roles.admins.arns)" >&2
    exit 1
fi
# A known-good release keeps its v* tag: only a rule of its own, ahead of the
# v* rule, keeps ECR from expiring it once 30 newer releases exist.
if ! awk '/rulePriority/ { p = $3 } /tagPatternList = \["known-good-\*"\]/ { kg = p } /tagPatternList = \["v\*"\]/ { v = p } END { exit !(kg != "" && v != "" && kg + 0 < v + 0) }' "$AWS"/modules/site/main.tf; then
    echo "modules/site: the ECR rule for known-good-* must come before the v* rule" >&2
    exit 1
fi
# Every tofu call on an environment names the state variables: the backend
# is configured from them, and OpenTofu evaluates them on every command.
if grep -nE 'tofu -chdir' "$AWS"/scripts/*.sh | grep -v -- '-var-file="$STATE_VARS"'; then
    echo "a tofu call above has no -var-file=\"\$STATE_VARS\"" >&2
    exit 1
fi

step "no static AWS key, pinned base images and actions"
"$ROOT/scripts/ci-check-no-static-aws-keys.sh"
"$ROOT/scripts/ci-check-pinned-images.sh" "$ROOT/Dockerfile" "$AWS/ops/Dockerfile"
"$ROOT/scripts/ci-check-pinned-actions.sh"

step "deploy/hosted: shellcheck, the catalogue build and the site setups"
shellcheck "$ROOT"/deploy/hosted/*.sh "$ROOT"/deploy/hosted/sites/*/*.sh
bash "$ROOT/deploy/hosted/test-build-catalogue.sh"
for t in "$ROOT"/deploy/hosted/sites/*/test-*.sh; do bash "$t"; done

echo
echo "infrastructure checks passed"
