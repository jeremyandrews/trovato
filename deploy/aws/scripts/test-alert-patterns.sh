#!/usr/bin/env bash
#
# Matches sample CloudTrail events against the event patterns that
# modules/alerts renders (BG71), with EventBridge's matching rules for the
# forms the module uses: literals, `wildcard`, and `anything-but` over
# `wildcard`. The module is planned in a scratch root against a mocked
# provider (fake keys, no validation, no account lookup): nothing is created
# and no AWS call is made. A global and a regional instance are both planned.
#
#   TOFU=/path/to/tofu deploy/aws/scripts/test-alert-patterns.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TOFU="${TOFU:-tofu}"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
ACCT=998249988223
FAILS=0

mkdir "$WORK/root"
cat >"$WORK/root/main.tf" <<TF
provider "aws" {
  region                      = "us-east-1"
  access_key                  = "test"
  secret_key                  = "test"
  skip_credentials_validation = true
  skip_requesting_account_id  = true
  skip_metadata_api_check     = true
  skip_region_validation      = true
}

module "global" {
  source                 = "$ROOT/deploy/aws/modules/alerts"
  name                   = "g"
  account_id             = "$ACCT"
  global                 = true
  guardduty              = true
  operator_role_patterns = local.operators
}

module "regional" {
  source                 = "$ROOT/deploy/aws/modules/alerts"
  name                   = "r"
  account_id             = "$ACCT"
  global                 = false
  operator_role_patterns = local.operators
}

locals {
  operators = [
    "arn:aws:sts::$ACCT:assumed-role/AWSReservedSSO_Admin_*/*",
    "arn:aws:sts::$ACCT:assumed-role/AWSServiceRoleForSSO/*",
  ]
}
TF
"$TOFU" -chdir="$WORK/root" init -backend=false -input=false >/dev/null
"$TOFU" -chdir="$WORK/root" plan -input=false -out="$WORK/plan" >/dev/null
"$TOFU" -chdir="$WORK/root" show -json "$WORK/plan" |
    jq '[.resource_changes[] | select(.type == "aws_cloudwatch_event_rule")
         | {key: .change.after.name, value: (.change.after.event_pattern | fromjson)}] | from_entries' >"$WORK/rules.json"

# rules <event-file> <prefix>: the rules (names) whose pattern matches.
rules() {
    jq -r --slurpfile e "$1" '
      def leaf($x; $v):
        if ($x | type) == "object" then
          if $x | has("wildcard") then
            ($v | type) == "string" and
            ($v | test("^" + ($x.wildcard | gsub("[.+?^${}()|\\[\\]\\\\]"; "\\\\" + .) | gsub("\\*"; ".*")) + "$"))
          elif $x | has("anything-but") then
            ($v != null) and ([$x["anything-but"].wildcard[] | . as $w | leaf({wildcard: $w}; $v)] | any | not)
          else false end
        else $x == $v end;
      def m($p; $e):
        if ($p | type) == "object" then
          ($e | type) == "object" and ($p | to_entries | all(. as $kv | ($e | has($kv.key)) and m($kv.value; $e[$kv.key])))
        else
          ($e | type) as $t | (if $t == "array" then $e[] else $e end) as $v | any($p[]; leaf(.; $v))
        end;
      to_entries[] | select(m(.value; $e[0])) | .key' "$WORK/rules.json" | grep -e "$2" || true
}

# event <name> <source> <detail-type> <eventSource> <eventName> <identity-type> <arn>
event() {
    jq -n --arg s "$2" --arg dt "$3" --arg es "$4" --arg en "$5" --arg ty "$6" --arg arn "$7" \
      '{source: $s, "detail-type": $dt, detail: {eventSource: $es, eventName: $en, userIdentity: {type: $ty, arn: $arn}}}' >"$WORK/$1.json"
}

check() { # check <name> <event> <prefix> <want: expected rule list, space separated, may be empty>
    local got
    got=$(rules "$WORK/$2.json" "$3" | sed 's/^[gr]-//' | sort -u | sort | tr '\n' ' ' | sed 's/ $//')
    if [ "$got" = "$4" ]; then echo "ok   $1"; else echo "FAIL $1: want [$4] got [$got]"; FAILS=$((FAILS + 1)); fi
}

API="AWS API Call via CloudTrail"
EKS="arn:aws:sts::$ACCT:assumed-role/AWSServiceRoleForAmazonEKS/eks-auto-mode-compute-7f51424d1bb9a994caf8"
SSO="arn:aws:sts::$ACCT:assumed-role/AWSReservedSSO_Admin_0123456789abcdef/jeremy"
event eks aws.events "$API" events.amazonaws.com PutRule AssumedRole "$EKS"
event sso aws.events "$API" events.amazonaws.com PutRule AssumedRole "$SSO"
event user aws.events "$API" events.amazonaws.com PutRule IAMUser "arn:aws:iam::$ACCT:user/someone"
event role aws.events "$API" events.amazonaws.com PutRule AssumedRole "arn:aws:sts::$ACCT:assumed-role/CiRole/run"
event root aws.signin "AWS Console Sign In via CloudTrail" signin.amazonaws.com ConsoleLogin Root "arn:aws:iam::$ACCT:root"
event rootsvc aws.events "$API" events.amazonaws.com PutRule Root "$EKS"
event stop aws.cloudtrail "$API" cloudtrail.amazonaws.com StopLogging AssumedRole "$EKS"
event iamsvc aws.iam "$API" iam.amazonaws.com AttachRolePolicy AssumedRole "$EKS"

check "a) the EKS Auto Mode PutRule pages nobody" eks "-page-" ""
check "b) the same event by an SSO admin is only a morning item" sso "-page-" ""
check "b) ...matching alerting-by-operator" sso "-morning-" "morning-alerting-by-operator"
check "c) an IAM user's PutRule pages alerting-by-other" user "-page-" "page-alerting-by-other"
check "c) a non-service role's PutRule pages alerting-by-other" role "-page-" "page-alerting-by-other"
check "c) ...and is no morning item" role "-morning-" ""
check "d) a root sign-in pages root-activity" root "-page-" "page-root-activity"
check "d) root through a service role's name still pages root-activity" rootsvc "-page-" "page-root-activity"
check "e) StopLogging by a service role pages trail-stopped" stop "-page-" "page-trail-stopped"
check "f) the service role event matches no morning rule" eks "-morning-" ""
check "f) a service role's IAM change matches no rule" iamsvc "-" ""

[ "$FAILS" -eq 0 ] || { echo "$FAILS alert pattern check(s) failed"; exit 1; }
echo "all alert pattern checks passed"
