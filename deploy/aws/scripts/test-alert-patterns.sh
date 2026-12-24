#!/usr/bin/env bash
#
# Matches sample CloudTrail events against the event patterns that
# modules/alerts renders (BG71), with EventBridge's matching rules for the
# forms the module uses: literals, `wildcard`, `prefix`, `exists` and
# `anything-but` over `wildcard`. A rule in the default state (ENABLED) is not shown a read-only
# call, as in AWS, so the matcher skips such a rule for a `readOnly` event.
# The input transformers of the targets (BG107) are rendered the way
# EventBridge does, over sample events, and compared to the expected text.
# The module is planned in a scratch root against a mocked
# provider (fake keys, no validation, no account lookup): nothing is created
# and no AWS call is made. A global and a regional instance are both planned.
#
#   TOFU=/path/to/tofu deploy/aws/scripts/test-alert-patterns.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TOFU="${TOFU:-tofu}"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
# shellcheck source=../../../scripts/ci-retry.sh
source "$ROOT/scripts/ci-retry.sh"
# The provider cache scripts/ci-infra-check.sh shares, or one of this run's.
export TF_PLUGIN_CACHE_DIR="${TF_PLUGIN_CACHE_DIR:-$WORK/plugin-cache}"
mkdir -p "$TF_PLUGIN_CACHE_DIR"
ACCT=998249988223
EMPTY="{}"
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
  smtp_user_name         = "trovato-ses-smtp"
}

module "regional" {
  source                 = "$ROOT/deploy/aws/modules/alerts"
  name                   = "r"
  account_id             = "$ACCT"
  global                 = false
  operator_role_patterns = local.operators
  drill_role_patterns    = ["arn:aws:sts::$ACCT:assumed-role/trovato-drill-restore/*"]
}

locals {
  operators = [
    "arn:aws:sts::$ACCT:assumed-role/AWSReservedSSO_Admin_*/*",
    "arn:aws:sts::$ACCT:assumed-role/AWSServiceRoleForSSO/*",
  ]
}
TF
# The provider is the one the environments commit, not whatever is newest.
cp "$ROOT/deploy/aws/envs/management/.terraform.lock.hcl" "$WORK/root/"
retry "tofu init (alert patterns)" "$TOFU" -chdir="$WORK/root" init -backend=false -input=false -lockfile=readonly >/dev/null
"$TOFU" -chdir="$WORK/root" plan -input=false -out="$WORK/plan" >/dev/null
"$TOFU" -chdir="$WORK/root" show -json "$WORK/plan" >"$WORK/plan.json"
jq '[.resource_changes[] | select(.type == "aws_cloudwatch_event_rule")
     | {key: .change.after.name, value: (.change.after.event_pattern | fromjson)}] | from_entries' "$WORK/plan.json" >"$WORK/rules.json"
jq '[.resource_changes[] | select(.type == "aws_cloudwatch_event_rule")
     | {key: .change.after.name, value: .change.after.state}] | from_entries' "$WORK/plan.json" >"$WORK/states.json"
jq '[.resource_changes[] | select(.type == "aws_cloudwatch_event_rule")
     | {key: .change.after.name, value: .change.after.description}] | from_entries' "$WORK/plan.json" >"$WORK/descriptions.json"
jq '[.resource_changes[] | select(.type == "aws_cloudwatch_event_target")
     | {key: .change.after.rule, value: (.change.after.input_transformer[0] // null)}] | from_entries' "$WORK/plan.json" >"$WORK/targets.json"

# rules <event-file> <prefix>: the rules (names) whose pattern matches. A
# matcher error fails the script; only "no rule matched" is an empty answer.
rules() {
    local out
    out=$(jq -r --slurpfile e "$1" --slurpfile st "$WORK/states.json" '
      def leaf($x; $v):
        if ($x | type) == "object" then
          if $x | has("wildcard") then
            ($v | type) == "string" and
            ($v | test("^" + ($x.wildcard | gsub("[.+?^${}()|\\[\\]\\\\]"; "\\\\" + .) | gsub("\\*"; ".*")) + "$"))
          elif $x | has("exists") then ($v != null) == $x.exists
          elif $x | has("prefix") then ($v | type) == "string" and ($v | startswith($x.prefix))
          elif ($x["anything-but"] | type) == "object" and ($x["anything-but"] | has("prefix")) then
            ($v | type) == "string" and ($v | startswith($x["anything-but"].prefix) | not)
          elif $x | has("anything-but") then
            ($v != null) and ([$x["anything-but"].wildcard[] | . as $w | leaf({wildcard: $w}; $v)] | any | not)
          else false end
        else $x == $v end;
      def m($p; $e):
        if ($p | type) == "object" then
          ($e // {}) as $e | ($e | type) == "object" and ($p | to_entries | all(. as $kv |
            if ($kv.value | type) == "array" and ($kv.value | length) == 1 and ($kv.value[0] | type) == "object" and ($kv.value[0] | has("exists"))
            then ($e | has($kv.key)) == $kv.value[0].exists
            elif [$kv.value | .. | objects | select(.exists == false)] != [] then m($kv.value; $e[$kv.key])
            else ($e | has($kv.key)) and m($kv.value; $e[$kv.key]) end))
        else
          ($e | type) as $t | (if $t == "array" then $e[] else $e end) as $v | any($p[]; leaf(.; $v))
        end;
      to_entries[] | select(($st[0][.key] == "ENABLED" and $e[0].detail.readOnly == true) | not)
      | select(m(.value; $e[0])) | .key' "$WORK/rules.json") || return 2
    printf '%s\n' "$out" | grep -e "$2" || [ $? -eq 1 ]
}

# event <name> <source> <detail-type> <eventSource> <eventName> <identity-type> <arn> [<requestParameters name>] [<extra detail, JSON>]
# The extra detail is a jq object (readOnly, sessionCredentialFromConsole, ...), merged recursively into detail.
event() {
    jq -n --arg s "$2" --arg dt "$3" --arg es "$4" --arg en "$5" --arg ty "$6" --arg arn "$7" --arg rn "${8:-}" \
      '{source: $s, "detail-type": $dt, detail: (({eventSource: $es, eventName: $en, userIdentity: {type: $ty, arn: $arn}}
         + (if $rn == "" then {} else {requestParameters: {name: $rn}} end)) * '"${9:-$EMPTY}"')}' >"$WORK/$1.json"
}

check() { # check <name> <event> <prefix> <want: expected rule list, space separated, may be empty>
    local got
    got=$(rules "$WORK/$2.json" "$3" | sort | tr '\n' ' ' | sed 's/ $//')
    if [ "$got" = "$4" ]; then echo "ok   $1"; else echo "FAIL $1: want [$4] got [$got]"; FAILS=$((FAILS + 1)); fi
}

API="AWS API Call via CloudTrail"
EKS="arn:aws:sts::$ACCT:assumed-role/AWSServiceRoleForAmazonEKS/eks-auto-mode-compute-7f51424d1bb9a994caf8"
SSO="arn:aws:sts::$ACCT:assumed-role/AWSReservedSSO_Admin_0123456789abcdef/jeremy"
event eks aws.events "$API" events.amazonaws.com PutRule AssumedRole "$EKS" EKSComputeManagedRule
event sso aws.events "$API" events.amazonaws.com PutRule AssumedRole "$SSO"
event user aws.events "$API" events.amazonaws.com PutRule IAMUser "arn:aws:iam::$ACCT:user/someone"
event role aws.events "$API" events.amazonaws.com PutRule AssumedRole "arn:aws:sts::$ACCT:assumed-role/CiRole/run"
event root aws.signin "AWS Console Sign In via CloudTrail" signin.amazonaws.com ConsoleLogin Root "arn:aws:iam::$ACCT:root"
event rootsvc aws.events "$API" events.amazonaws.com PutRule Root "$EKS"
event stop aws.cloudtrail "$API" cloudtrail.amazonaws.com StopLogging AssumedRole "$EKS"
event iamsvc aws.iam "$API" iam.amazonaws.com AttachRolePolicy AssumedRole "$EKS"
event ssoprov aws.iam "$API" iam.amazonaws.com AttachRolePolicy AssumedRole "arn:aws:sts::$ACCT:assumed-role/AWSServiceRoleForSSO/provisioning"

check "a) the EKS Auto Mode PutRule pages nobody" eks "-page-" ""
check "b) the same event by an SSO admin is only a morning item" sso "-page-" ""
check "b) ...matching alerting-by-operator" sso "-morning-" "g-morning-alerting-by-operator r-morning-alerting-by-operator"
check "c) an IAM user's PutRule pages alerting-by-other" user "-page-" "g-page-alerting-by-other r-page-alerting-by-other"
check "c) a non-service role's PutRule pages alerting-by-other" role "-page-" "g-page-alerting-by-other r-page-alerting-by-other"
check "c) ...and is no morning item" role "-morning-" ""
check "d) a root sign-in pages root-sign-in" root "-page-" "g-page-root-sign-in r-page-root-sign-in"
check "d) root through a service role's name still pages root-change" rootsvc "-page-" "g-page-root-change r-page-root-change"
check "e) StopLogging by a service role pages trail-stopped" stop "-page-" "r-page-trail-stopped"
check "f) the service role event matches no morning rule" eks "-morning-" ""
check "f) a service role's IAM change matches no rule" iamsvc "-" ""
check "b) AWSServiceRoleForSSO provisioning stays a morning item" ssoprov "-morning-" "g-morning-iam-by-operator"
check "b) ...and pages nobody" ssoprov "-page-" ""

# BG16e: the SMTP user's rule is only where SES is on.
event smtpapi aws.s3 "$API" s3.amazonaws.com ListBuckets IAMUser "arn:aws:iam::$ACCT:user/smtp" "" '{readOnly: true, userIdentity: {userName: "trovato-ses-smtp"}}'
check "g) the SMTP key against an API pages where SES is on, and has no rule where it is off" smtpapi "-page-" "g-page-smtp-key-used-on-an-api"

# BG16e: the restore drill deletes its own copy of the database unannounced;
# anyone else's deletion, and anything else that role did, still pages.
DRILL="arn:aws:sts::$ACCT:assumed-role/trovato-drill-restore/eks-trovato"
event drilldelete aws.rds "$API" rds.amazonaws.com DeleteDBInstance AssumedRole "$DRILL" "" '{requestParameters: {dBInstanceIdentifier: "drill-20270106090012"}}'
event drilltries aws.rds "$API" rds.amazonaws.com DeleteDBInstance AssumedRole "$DRILL" "" '{errorCode: "AccessDenied", requestParameters: {dBInstanceIdentifier: "trovato"}}'
event drilldenied aws.rds "$API" rds.amazonaws.com DeleteDBInstance AssumedRole "$DRILL" "" '{errorCode: "AccessDenied", requestParameters: null}'
event drillkey aws.kms "$API" kms.amazonaws.com ScheduleKeyDeletion AssumedRole "$DRILL" "" '{errorCode: "AccessDenied"}'
event failoverkey aws.kms "$API" kms.amazonaws.com ScheduleKeyDeletion AssumedRole "arn:aws:sts::$ACCT:assumed-role/trovato-drill-failover/eks-trovato" "" '{errorCode: "AccessDenied"}'
event otherdelete aws.rds "$API" rds.amazonaws.com DeleteDBInstance AssumedRole "arn:aws:sts::$ACCT:assumed-role/CiRole/run"
event drillrule aws.events "$API" events.amazonaws.com DeleteRule AssumedRole "$DRILL"
check "h) the restore drill deleting its copy alerts nobody" drilldelete "-" ""
check "h) its role asking to delete the site's database pages" drilltries "-page-" "r-page-restore-drill-deleted-other"
check "h) and so does a refused call that does not say which" drilldenied "-page-" "r-page-restore-drill-deleted-other"
check "h) and any other tampering it tries" drillkey "r-page-restore" "r-page-restore-drill-changed-more"
check "h) the failover drill's role is exempt from nothing" failoverkey "r-page-audit" "r-page-audit-or-backup-by-other"
check "h) another role deleting a database pages" otherdelete "-page-" "r-page-audit-or-backup-by-other"
check "h) the drill role touching an alert rule still pages" drillrule "r-page-" "r-page-alerting-by-other"

# Identity Center's people and their second factors, and a second way into the
# cluster, by anyone, an admin's own role too.
event mfa aws.sso-directory "$API" sso-directory.amazonaws.com DeleteMfaDeviceForUser AssumedRole "$SSO" "" '{readOnly: false}'
event source aws.sso-directory "$API" sso-directory.amazonaws.com DisableDirectory AssumedRole "$SSO" "" '{readOnly: false}'
event people aws.sso-directory "$API" sso-directory.amazonaws.com ListMfaDevicesForUser AssumedRole "$SSO" "" '{readOnly: true}'
event search aws.sso-directory "$API" sso-directory.amazonaws.com SearchUsers AssumedRole "$SSO" "" '{readOnly: true}'
event oidc aws.eks "$API" eks.amazonaws.com AssociateIdentityProviderConfig AssumedRole "$SSO" "" '{readOnly: false}'
event oidcother aws.eks "$API" eks.amazonaws.com AssociateIdentityProviderConfig AssumedRole "arn:aws:sts::$ACCT:assumed-role/CiRole/run" "" '{readOnly: false}'
check "i) a second factor taken from an account pages, by an admin too" mfa "-page-" "r-page-identity-source-or-mfa"
check "i) so does another source of people" source "-page-" "r-page-identity-source-or-mfa"
check "i) looking at the people alerts nobody" people "" ""
check "i) nor does a search" search "" ""
check "i) an admin letting another identity provider into the cluster is a morning item" oidc "" "r-morning-cluster-access-by-operator"
check "i) by anyone else it pages" oidcother "" "r-page-cluster-access-by-other"

# BG107: root pages on what matters, once per console visit.
ROOT_ARN="arn:aws:iam::953326304502:root"
event plan aws.freetier "$API" freetier.amazonaws.com GetAccountPlanState Root "$ROOT_ARN" "" \
    '{readOnly: true, sessionCredentialFromConsole: "true", eventID: "aaaaaaaa-0000-0000-0000-000000000001", sourceIPAddress: "bcm-recommended-actions.amazonaws.com", userIdentity: {type: "Root", arn: "arn:aws:iam::953326304502:root", invokedBy: "bcm-recommended-actions.amazonaws.com", sessionContext: {attributes: {mfaAuthenticated: "true"}}}}'
event loginfail aws.signin "AWS Console Sign In via CloudTrail" signin.amazonaws.com ConsoleLogin Root "$ROOT_ARN" "" \
    '{responseElements: {ConsoleLogin: "Failure"}}'
event loginok aws.signin "AWS Console Sign In via CloudTrail" signin.amazonaws.com ConsoleLogin Root "$ROOT_ARN" "" '{responseElements: {ConsoleLogin: "Success"}}'
event smtplogin aws.signin "AWS Console Sign In via CloudTrail" signin.amazonaws.com ConsoleLogin IAMUser "arn:aws:iam::$ACCT:user/smtp" "" '{userIdentity: {userName: "trovato-ses-smtp"}, responseElements: {ConsoleLogin: "Failure"}, additionalEventData: {MFAUsed: "No"}, eventID: "dddddddd-0000-0000-0000-000000000004", sourceIPAddress: "203.0.113.9"}'
event rootwrite aws.s3 "$API" s3.amazonaws.com PutBucketPolicy Root "$ROOT_ARN" "" '{readOnly: false, sessionCredentialFromConsole: "true"}'
event rootkeywrite aws.s3 "$API" s3.amazonaws.com PutBucketPolicy Root "$ROOT_ARN" "" '{readOnly: false}'
event rootread aws.s3 "$API" s3.amazonaws.com ListBuckets Root "$ROOT_ARN" "" '{readOnly: true}'
event rootreadconsole aws.s3 "$API" s3.amazonaws.com ListBuckets Root "$ROOT_ARN" "" '{readOnly: true, sessionCredentialFromConsole: "true"}'

check "a) the 14:08 GetAccountPlanState from a root console session matches no rule" plan "" ""
check "b) a root sign-in matches root-sign-in only" root "" "g-page-root-sign-in r-page-root-sign-in"
check "b) a successful root sign-in (responseElements Success) matches root-sign-in only" loginok "" "g-page-root-sign-in r-page-root-sign-in"
check "b) a failed root sign-in matches root-sign-in only" loginfail "" "g-page-root-sign-in r-page-root-sign-in"
check "c) a root write from a console session matches root-change among the root rules" rootwrite "-root-" "g-page-root-change r-page-root-change"
check "c) a root write with no console session matches root-change among the root rules" rootkeywrite "-root-" "g-page-root-change r-page-root-change"
check "d) a root read with no console session matches root-read-outside-console" rootread "" "g-page-root-read-outside-console r-page-root-read-outside-console"
check "d) a root read from a console session matches nothing" rootreadconsole "" ""

# The templates: a sample event through the rendered input_transformer, the way
# EventBridge does (a path absent from the event leaves its variable empty),
# compared to the expected text. Each line of the template is in double quotes;
# a rendered message has no JSON, no `null` and no placeholder left.
render() { # render <rule name> <event-file>
    jq -r --slurpfile e "$2" --arg r "$1" '
      .[$r] as $t | if $t == null then "NO INPUT TRANSFORMER" else
      ($t.input_paths | to_entries
        | map(. as $kv | {key, value: ($e[0] | getpath($kv.value | ltrimstr("$.") | split(".")) | if . == null then "" else tostring end)}) | from_entries) as $v
      | $t.input_template | split("\n")
      | map(ltrimstr("\"") | rtrimstr("\"") | gsub("\\\\\""; "\"")
            | reduce ($v | to_entries[]) as $kv (.; gsub("<" + $kv.key + ">"; $kv.value)))
      | join("\n") end' "$WORK/targets.json"
}
check_text() { # check_text <name> <rule> <event> <expected text>
    local got
    # An empty value leaves a trailing space; the expected text has none.
    got=$(render "$2" "$WORK/$3.json" | sed 's/ *$//')
    if [ "$got" = "$4" ] && ! printf '%s' "$got" | grep -qE '[{}<>]|"detail"|null'; then echo "ok   $1"
    else echo "FAIL $1: want"; printf '%s\n' "$4"; echo "got"; printf '%s\n' "$got"; FAILS=$((FAILS + 1)); fi
}

BARE=$(jq '[to_entries[] | select(.value == null)] | length' "$WORK/targets.json")
if [ "$BARE" = 0 ]; then echo "ok   every target has an input transformer"
else echo "FAIL $BARE target(s) have no input transformer"; FAILS=$((FAILS + 1)); fi

# Top level fields the sample events share.
for n in plan root loginfail smtplogin; do
    jq '. + {account: "953326304502", region: "us-east-1", time: "2026-12-15T14:08:01Z"}' "$WORK/$n.json" >"$WORK/$n.t" && mv "$WORK/$n.t" "$WORK/$n.json"
done
jq '.detail.userIdentity.arn = "arn:aws:iam::953326304502:root" | .detail += {eventID: "bbbbbbbb-0000-0000-0000-000000000002", sourceIPAddress: "45.141.229.84", additionalEventData: {MFAUsed: "Yes"}, responseElements: {ConsoleLogin: "Success"}}' \
    "$WORK/root.json" >"$WORK/root.t" && mv "$WORK/root.t" "$WORK/root.json"
jq -n '{source: "aws.iam", "detail-type": "AWS API Call via CloudTrail", account: "998249988223", region: "us-east-1", time: "2026-12-15T14:10:00Z",
  detail: {eventSource: "iam.amazonaws.com", eventName: "AttachRolePolicy", readOnly: false, eventID: "cccccccc-0000-0000-0000-000000000003",
    userIdentity: {type: "AssumedRole", arn: "arn:aws:sts::998249988223:assumed-role/CiRole/run"}}}' >"$WORK/bare.json"
jq -n '{source: "aws.guardduty", "detail-type": "GuardDuty Finding", account: "998249988223", region: "eu-south-1", time: "2026-12-15T15:00:00Z",
  detail: {id: "f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0", title: "Unusual console sign-in", severity: 8, type: "UnauthorizedAccess:IAMUser/ConsoleLoginSuccess.B"}}' >"$WORK/finding.json"

check_text "template) the 14:08 root read through the CloudTrail template" g-page-root-read-outside-console plan "freetier.amazonaws.com GetAccountPlanState by Root arn:aws:iam::953326304502:root in 953326304502, us-east-1.
rule: The root user read through an API outside a console session
account: 953326304502
region: us-east-1
who: arn:aws:iam::953326304502:root
event: freetier.amazonaws.com GetAccountPlanState
read only: true
source IP: bcm-recommended-actions.amazonaws.com
MFA: true
time (UTC): 2026-12-15T14:08:01Z
event id: aaaaaaaa-0000-0000-0000-000000000001
https://us-east-1.console.aws.amazon.com/cloudtrailv2/home?region=us-east-1#/events/aaaaaaaa-0000-0000-0000-000000000001"
check_text "template) a root ConsoleLogin through the sign-in template" g-page-root-sign-in root "Root user sign-in attempt to the Trovato console, result Success, account 953326304502.
rule: A root user sign-in attempt to the console (success or failure)
result: Success
account: 953326304502
region: us-east-1
who: arn:aws:iam::953326304502:root
event: signin.amazonaws.com ConsoleLogin
source IP: 45.141.229.84
MFA: Yes
time (UTC): 2026-12-15T14:08:01Z
event id: bbbbbbbb-0000-0000-0000-000000000002
https://us-east-1.console.aws.amazon.com/cloudtrailv2/home?region=us-east-1#/events/bbbbbbbb-0000-0000-0000-000000000002"
check_text "template) a GuardDuty finding" g-page-guardduty-high finding "GuardDuty finding, severity 8: Unusual console sign-in
rule: GuardDuty finding of high or critical severity
title: Unusual console sign-in
severity: 8
type: UnauthorizedAccess:IAMUser/ConsoleLoginSuccess.B
account: 998249988223
region: eu-south-1
finding id: f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0
time (UTC): 2026-12-15T15:00:00Z
https://eu-south-1.console.aws.amazon.com/guardduty/home?region=eu-south-1#/findings?macros=current&fId=f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0"
check_text "template) an event with no source IP and no MFA" g-page-iam-by-other bare "iam.amazonaws.com AttachRolePolicy by AssumedRole arn:aws:sts::998249988223:assumed-role/CiRole/run in 998249988223, us-east-1.
rule: IAM changed by a principal that is neither an operator nor an AWS service linked role
account: 998249988223
region: us-east-1
who: arn:aws:sts::998249988223:assumed-role/CiRole/run
event: iam.amazonaws.com AttachRolePolicy
read only: false
source IP:
MFA:
time (UTC): 2026-12-15T14:10:00Z
event id: cccccccc-0000-0000-0000-000000000003
https://us-east-1.console.aws.amazon.com/cloudtrailv2/home?region=us-east-1#/events/cccccccc-0000-0000-0000-000000000003"
check_text "template) a failed root sign-in does not say root signed in" g-page-root-sign-in loginfail "Root user sign-in attempt to the Trovato console, result Failure, account 953326304502.
rule: A root user sign-in attempt to the console (success or failure)
result: Failure
account: 953326304502
region: us-east-1
who: arn:aws:iam::953326304502:root
event: signin.amazonaws.com ConsoleLogin
source IP:
MFA:
time (UTC): 2026-12-15T14:08:01Z
event id:
https://us-east-1.console.aws.amazon.com/cloudtrailv2/home?region=us-east-1#/events/"
check_text "template) the SMTP user's console sign-in keeps its result and MFA" g-page-smtp-key-used-on-an-api smtplogin "signin.amazonaws.com ConsoleLogin by IAMUser arn:aws:iam::998249988223:user/smtp in 953326304502, us-east-1.
rule: The SES SMTP user's key was used against an AWS API
account: 953326304502
region: us-east-1
who: arn:aws:iam::998249988223:user/smtp
event: signin.amazonaws.com ConsoleLogin
read only:
sign-in result: Failure
source IP: 203.0.113.9
MFA: No
time (UTC): 2026-12-15T14:08:01Z
event id: dddddddd-0000-0000-0000-000000000004
https://us-east-1.console.aws.amazon.com/cloudtrailv2/home?region=us-east-1#/events/dddddddd-0000-0000-0000-000000000004"

# Every target, page and morning, global and regional: its template is the one
# its rule's event kind needs and it names its own rule's description. The kind
# follows from the rule's pattern; the template is told apart by a line only it has.
BADT=$(jq -r --slurpfile r "$WORK/rules.json" --slurpfile d "$WORK/descriptions.json" '
  to_entries[] | .key as $k | .value.input_template as $t | $r[0][$k] as $p | $d[0][$k] as $desc
  | (if ($p.source // []) == ["aws.guardduty"] then "guardduty"
     elif ($p."detail-type" // []) == ["AWS Console Sign In via CloudTrail"] then "signin"
     elif ($p."detail-type" // []) | length == 2 then "smtp"
     else "api" end) as $kind
  | ({guardduty: "finding id: ", signin: "result: <result>", smtp: "sign-in result: ", api: "read only: <read_only>"}[$kind]) as $sig
  | select(($t | contains("rule: " + $desc)) and ($t | contains($sig)) and
      (($kind == "guardduty") == ($t | contains("GuardDuty finding"))) and
      (($kind == "signin") == ($t | contains("sign-in attempt"))) and
      (($kind != "guardduty") == ($t | contains("cloudtrailv2/home"))) | not)
  | $k + " (" + $kind + ")"' "$WORK/targets.json")
if [ -z "$BADT" ]; then echo "ok   every target carries its own kind's template and its rule's description"
else echo "FAIL targets with the wrong template:"; printf '%s\n' "$BADT"; FAILS=$((FAILS + 1)); fi

[ "$FAILS" -eq 0 ] || { echo "$FAILS alert pattern check(s) failed"; exit 1; }
echo "all alert pattern checks passed"
