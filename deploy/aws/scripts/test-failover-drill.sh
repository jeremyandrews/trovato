#!/usr/bin/env bash
# shellcheck disable=SC2015 # `A && ok || bad`: ok never fails
# failover-drill.sh against a fake aws, kubectl and curl: what each drill
# breaks, what it counts and against which budget, what it undoes, and that it
# breaks nothing asleep, on a failing site or in a dry run. No cluster and no
# AWS account. Run by scripts/ci-infra-check.sh.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILS=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }
mkdir "$WORK/bin"

# The fakes answer from the files of $ST and log every call to $ST/calls.
cat >"$WORK/bin/aws" <<'SH'
#!/usr/bin/env bash
echo "aws $*" >>"$ST/calls"
case "$1 $2" in
    "rds describe-db-instances")
        # The first call is whether the site is awake.
        if [[ -e "$ST/no-db" && "$(grep -c "rds describe-db-instances" "$ST/calls")" -gt 1 ]]; then exit 255; fi
        printf '{"MultiAZ":%s,"DBInstanceStatus":"available","AvailabilityZone":"%s"}\n' "$(cat "$ST/multi_az")" "$(cat "$ST/db_zone")" ;;
    "rds reboot-db-instance") echo z-moved >"$ST/db_zone"; "$ST/break" ;;
    "elasticache describe-replication-groups")
        p="$(cat "$ST/primary")"
        jq -n --arg p "$p" '{Status: "available", NodeGroups: [{NodeGroupMembers: [{CacheClusterId: "c1", PreferredAvailabilityZone: "z2"}, {CacheClusterId: "c2", PreferredAvailabilityZone: "z1"}] | map(. + {CurrentRole: (if .CacheClusterId == $p then "primary" else "replica" end)})}]}' ;;
    "elasticache test-failover") echo c2 >"$ST/primary"; "$ST/break" ;;
    "arc-zonal-shift start-zonal-shift") echo shift-1; "$ST/break" ;;
    "fis start-experiment") echo exp-1; cp "$ST/pods_after" "$ST/pods"; "$ST/break" ;;
    "fis get-experiment") cat "$ST/experiment" ;;
esac
SH
cat >"$WORK/bin/kubectl" <<'SH'
#!/usr/bin/env bash
echo "kubectl $*" >>"$ST/calls"
size="$(cat "$ST/size")"
case "$*" in
    *"patch hpa"*) all="$*"; n="${all#*minReplicas\":}"; echo "${n%%\}*}" >"$ST/size" ;;
    *"get hpa"*) echo '{"spec":{"minReplicas":3,"maxReplicas":4}}' ;;
    "get nodes -o json") jq -n '{items: [1, 2, 3 | {metadata: {name: "n\(.)", labels: {"topology.kubernetes.io/zone": "z\(.)", "topology.k8s.aws/zone-id": "id\(.)"}}}]}' ;;
    "get node n1 -o json") [[ ! -e "$ST/no-node" ]] || exit 1; echo '{"metadata":{"labels":{"topology.kubernetes.io/zone":"z1"}}}' ;;
    "get node n2 -o json") echo '{"metadata":{"name":"n2"},"spec":{}}' ;;
    # Zone 2 has a second node, which someone closed before the drill.
    "get nodes -l topology.kubernetes.io/zone="*) [[ ! -e "$ST/no-zone-nodes" ]] || exit 1
        all="$*"; z="${all#*zone=z}"; jq -n --arg n "n${z%% *}" '{items: [{metadata: {name: $n}, spec: {}}, {metadata: {name: "\($n)-closed"}, spec: {unschedulable: true}}]}' ;;
    *"get pods"*"status.phase=Pending"*) cat "$ST/pending" ;;
    *"get pods"*) jq -n --slurpfile on "$ST/pods" '{items: [$on[0][] | {metadata: {name: .[0]}, spec: {nodeName: .[1]}, status: {conditions: [{type: "Ready", status: "True"}]}}]}' ;;
    *"get deployment"*)
        ready="$size"
        [[ ! -s "$ST/pending" ]] || ! grep -q "^drain " "$ST/calls.drained" 2>/dev/null || ready=2
        jq -n --argjson ready "$ready" --argjson size "$size" '{metadata: {generation: 1}, spec: {replicas: $size}, status: {observedGeneration: 1, replicas: $size, readyReplicas: $ready, unavailableReplicas: ($size - $ready)}}'
        ;;
    *"get ingress"*) printf 'alb.example' ;;
    "get nodeclaims"*) if [[ -e "$ST/claim-gone" ]]; then echo '{"items":[]}'; else echo '{"items":[{"metadata":{"name":"claim-2"},"status":{"nodeName":"n2"}}]}'; fi ;;
    "delete nodeclaims"*)
        [[ ! -e "$ST/claim-refused" ]] || exit 1
        [[ -e "$ST/claim-stays" ]] || : >"$ST/claim-gone" ;;
    "drain "*)
        echo "drain $*" >>"$ST/calls.drained"
        "$ST/break"
        # One whose pods will not leave: ended only by the drill.
        if [[ -e "$ST/hangs" ]]; then echo $$ >"$ST/hangs"; exec sleep 300; fi
        # The zone's servers go elsewhere, or come back to it.
        [[ -e "$ST/stays" ]] || cp "$ST/pods_after" "$ST/pods"
        ;;
    *"delete pod"*) "$ST/break"; cp "$ST/pods_after" "$ST/pods" ;;
esac
SH
# Fails while $ST/down holds a time that has not come.
cat >"$WORK/bin/curl" <<'SH'
#!/usr/bin/env bash
echo "curl $*" >>"$ST/curl"
all="$*"
[[ "$all" == *"-o "* ]] && { out="${all#*-o }"; out="${out%% *}"; }
if [[ -s "$ST/down" ]] && (($(date +%s) < $(cat "$ST/down"))); then printf '503 0.010'; exit 0; fi
broken=no
if grep -qE "delete pod" "$ST/calls"; then broken=yes; fi
# Once something is broken: answers cut short, a made token that is not in the
# answer, or writes that never end.
if [[ $broken == yes && -e "$ST/cut-short" && "$*" == *"/admin/people"* ]]; then printf '200 0.020'; exit 18; fi
if [[ $broken == yes && -e "$ST/no-id" && "$*" == *"-X POST"* ]]; then echo '{"na' >"$out"; printf '201 0.020'; exit 0; fi
if [[ $broken == yes && -e "$ST/silent" && "$*" == *"-X POST"* ]]; then exec sleep 12; fi
case "$*" in
    *"-X POST"*) echo '{"id":"t1"}' >"$out"; printf '201 0.020' ;;
    *"-X DELETE"*) printf '204 0.020' ;;
    *"-w "*) printf '200 %s' "$(cat "$ST/took")" ;;
    *) echo '{"data":[{"id":"left","name":"failover drill"},{"id":"other","name":"mine"}]}' ;;
esac
SH
chmod +x "$WORK/bin"/*

# state <seconds the break lasts>: a platform that is awake and whole.
state() {
    ST="$WORK/st$((N = ${N:-0} + 1))"
    export ST
    mkdir "$ST"
    echo true >"$ST/multi_az"; echo z3 >"$ST/db_zone"; echo c1 >"$ST/primary"; echo completed >"$ST/experiment"
    echo 0.050 >"$ST/took"; : >"$ST/pending"; : >"$ST/calls"; : >"$ST/curl"
    echo 3 >"$ST/size"
    echo '[["p1","n1"],["p2","n2"],["p3","n3"],["p4","n1"]]' >"$ST/pods"
    echo '[["p1","n1"],["p3","n3"],["p4","n1"],["p5","n3"]]' >"$ST/pods_after"
    # shellcheck disable=SC2016 # expanded when it runs
    printf '#!/usr/bin/env bash\n[[ %s == 0 ]] || echo $(($(date +%%s) + %s)) >"$ST/down"\n' "$1" "$1" >"$ST/break"
    chmod +x "$ST/break"
}
drill() { # drill <args>: rc in $RC, output in $ST/out
    RC=0
    PATH="$WORK/bin:$PATH" STEADY_SECS=2 POLL_SECS=1 PACE_SECS=0.2 WRITE_PACE_SECS=0.2 REPLACE_SECS=3 REPLACE_NODE_SECS=3 HEALED_SECS="${HEALED_SECS:-600}" LAUNCH_RATE="${LAUNCH_RATE:-1}" NODE_NAME=n1 \
        AWS_REGION=eu-south-1 SOURCE_DB=trovato CACHE_GROUP=trovato SITE=site CLUSTER_ARN=arn:cluster MORNING_TOPIC_ARN=arn:morning \
        FIS_TEMPLATES='{"z1":"tpl-1","z2":"tpl-2","z3":"tpl-3"}' LOAD_HOST=site.example LOAD_TOKEN="$TOKEN" RESULTS_CONFIGMAP=results \
        "$HERE/failover-drill.sh" "$@" >"$ST/out" 2>&1 &
    echo $! >"$ST/pid"
    wait $! || RC=$?
}
TOKEN=secret-drill-token
called() { if grep -qF -- "$2" "$ST/calls"; then ok "$1"; else bad "$1: no call '$2'"; sed 's/^/     /' "$ST/calls"; fi; }
not_called() { if grep -qE -- "$2" "$ST/calls"; then bad "$1: $(grep -E -- "$2" "$ST/calls" | head -n 1)"; else ok "$1"; fi; }
said() { if grep -qE -- "$2" "$ST/out"; then ok "$1"; else bad "$1: nothing matches '$2'"; sed 's/^/     /' "$ST/out"; fi; }
passed() { [[ "$RC" == 0 ]] && ok "$1" || { bad "$1 (exit $RC)"; sed 's/^/     /' "$ST/out"; }; }
failed() { [[ "$RC" != 0 ]] && ok "$1" || { bad "$1: it passed"; sed 's/^/     /' "$ST/out"; }; }
changes='reboot|test-failover|start-|delete|cordon|drain'

# These run at once, each on its own state; the checks follow in order.
one() { local s="$1"; shift; (export ST="$s"; drill "$@"; echo "$RC" >"$ST/rc") & }
use() { ST="$1"; RC="$(cat "$ST/rc")"; }
state 1; pod="$ST"; one "$pod" pod
state 6; slow="$ST"; BUDGET_POD=3 one "$slow" pod
state 1; node="$ST"; one "$node" node
state 1; database="$ST"; one "$database" database
state 1; cache="$ST"; one "$cache" cache
state 0; planned="$ST"; one "$planned" zone-planned
state 2; dropped="$ST"; one "$dropped" zone-planned
state 0; lagging="$ST"; echo 1.500 >"$ST/took"; one "$lagging" zone-planned
state 0; full="$ST"; echo pod/p9 >"$ST/pending"; one "$full" zone-planned
state 0; stays="$ST"; : >"$ST/stays"; one "$stays" zone-planned
state 0; blind="$ST"; : >"$ST/no-zone-nodes"; one "$blind" zone-planned
state 0; thin="$ST"; LAUNCH_RATE=100000 one "$thin" zone-planned
state 1; cut="$ST"; one "$cut" zone-unplanned
state 0; lost="$ST"; : >"$ST/no-node"; one "$lost" zone-unplanned
state 0; nodb="$ST"; : >"$ST/no-db"; one "$nodb" zone-unplanned
state 0; refused="$ST"; : >"$ST/claim-refused"; one "$refused" node
state 0; kept="$ST"; : >"$ST/claim-stays"; one "$kept" node
state 0; short="$ST"; : >"$ST/cut-short"; HEALED_SECS=2 one "$short" pod
state 0; noid="$ST"; : >"$ST/no-id"; HEALED_SECS=2 one "$noid" pod
state 0; silent="$ST"; : >"$ST/silent"; HEALED_SECS=6 one "$silent" pod
state 1; stuck="$ST"; echo failed >"$ST/experiment"; one "$stuck" zone-unplanned
state 0; stopped="$ST"; : >"$ST/hangs"; one "$stopped" zone-planned
state 0; asleep="$ST"; echo false >"$ST/multi_az"; one "$asleep" all
state 0; broken="$ST"; echo 99999999999 >"$ST/down"; one "$broken" pod
# Stopped as Kubernetes stops it, by a signal to the script alone, while a
# drain hangs. Left to the drain it would end five minutes later.
until [[ -s "$stopped/hangs" ]]; do sleep 0.2; done
kill -TERM "$(cat "$stopped/pid")"
wait

use "$pod"
passed "a killed server that is back within the budget passes"
called "the server is killed with no grace" "kubectl -n site delete pod p1 --grace-period=0 --force"
said "failed requests of each kind are counted" 'pod passed: failed page views [0-9]+/[0-9]+, admin pages [0-9]+/[0-9]+, writes [0-9]+/[0-9]+; recovered in [0-9]+ s \(budget 15 s\)'
grep -q -- "-X DELETE https://site.example/api/v1/tokens/t1" "$ST/curl" && ok "a token the load makes is revoked" || bad "the load leaves its tokens behind"
called "the result is stored" "patch configmap results"
not_called "a drill that passes sends no message" "sns publish"
if grep -q "$TOKEN" "$ST/calls" "$ST/curl" "$ST/out"; then bad "the token is on a command line or in the output"; else ok "the token is on no command line and not in the output"; fi
grep -q -- "-X DELETE https://site.example/api/v1/tokens/left" "$ST/curl" && ok "tokens left behind are revoked" || bad "a token left behind stays"
grep -q "tokens/other" "$ST/curl" && bad "another token of the account was revoked" || ok "no other token is touched"
use "$slow"
failed "a server back too late fails"
said "with the time it took and the budget" 'pod FAILED: .*recovered in [0-9]+ s \(budget 3 s\)'
called "and sends a morning message" "aws sns publish --topic-arn arn:morning"
use "$node"
passed "a lost node passes"
called "the node taken is not the drill's own" "delete nodeclaims.karpenter.sh claim-2"
called "its servers go with no grace" "delete pod p2 --grace-period=0 --force"
called "and is uncordoned if it comes back" "kubectl uncordon n2"
use "$refused"
failed "a node that could not be replaced fails"
called "and is not left cordoned" "kubectl uncordon n2"
use "$kept"
failed "a machine that stays fails"
use "$short"
failed "answers that are cut short are failures"
said "whatever their status" 'pod FAILED: .*admin pages [1-9][0-9]*/'
use "$noid"
failed "a token that is not in its answer is a failed write"
said "and is counted" 'pod FAILED: .*writes [1-9][0-9]*/'
use "$silent"
failed "a load that has stopped is not a site that serves"
use "$database"
passed "a database failover passes"
called "it is a forced failover" "aws rds reboot-db-instance --db-instance-identifier trovato --force-failover"
use "$cache"
passed "a Valkey failover passes"
called "it is a test failover" "aws elasticache test-failover --replication-group-id trovato --node-group-id 0001"
use "$planned"
passed "a drained zone with no failed request passes"
called "traffic is shifted away first, by zone id" "start-zonal-shift --resource-identifier arn:cluster --away-from id2 --expires-in 1h"
called "the nodes are drained" "kubectl drain n2"
called "also one that was closed before" "kubectl drain n2-closed"
called "then uncordoned" "kubectl uncordon n2"
not_called "but not the one that was closed before" "cordon n2-closed"
called "and the shift is cancelled" "cancel-zonal-shift --zonal-shift-id shift-1"
if awk '/patch hpa trovato .*"minReplicas":4/ { up = NR } /start-zonal-shift/ { shift = NR } /patch hpa trovato .*"minReplicas":3/ { down = NR } END { exit !(up && shift && down && up < shift && shift < down) }' "$ST/calls"; then
    ok "with the most servers the site may have, and its own number after"
else
    bad "the zone was not emptied with the most servers: $(grep -E "hpa|start-zonal" "$ST/calls")"
fi
use "$stays"
failed "a zone that still holds a server fails, ready or not"
use "$blind"
failed "a zone whose nodes cannot be listed fails"
not_called "and nothing is shifted" "start-zonal-shift"
use "$thin"
failed "two zones that serve less than launch traffic fail"
said "and it says how much they served" "[0-9]+ requests a second were served, under launch's 100000"
use "$dropped"
failed "a drained zone that loses a request fails"
called "and is still undone" "cancel-zonal-shift --zonal-shift-id shift-1"
use "$lagging"
failed "two zones slower than the latency SLO fail"
use "$full"
failed "a server left pending fails"
said "and it says two zones do not carry the load" 'two zones do not carry the load'
use "$stopped"
failed "a drill stopped half way fails"
called "a stopped drill uncordons its nodes" "kubectl uncordon n2"
called "and cancels the shift" "cancel-zonal-shift --zonal-shift-id shift-1"
called "and says so in the morning" "aws sns publish"
if kill -0 "$(cat "$ST/hangs")" 2>/dev/null; then bad "the drain it waited for goes on"; else ok "and ends the drain it waited for"; fi
use "$cut"
passed "a zone cut off passes once its servers are replaced"
called "the zone holds neither the database's primary nor the drill" "start-experiment --experiment-template-id tpl-2"
use "$lost"
failed "a drill that does not know its own zone fails"
not_called "and cuts nothing off" "start-experiment"
use "$nodb"
failed "nor does one that cannot see the database"
not_called "cut anything off" "start-experiment"
use "$stuck"
failed "an experiment that did not complete fails"
use "$asleep"
passed "asleep nothing is drilled"
not_called "and nothing is broken" "$changes"
said "and it says so" '^asleep: '
use "$broken"
failed "a site that is already failing is not drilled"
not_called "nothing is broken on it" "$changes"
called "and the morning hears of it" "aws sns publish"

# A dry run: every call that changes something, and none made.
state 0
drill all --dry-run
passed "a dry run of every drill"
for call in 'aws rds reboot-db-instance .*--force-failover' 'aws elasticache test-failover' 'aws arc-zonal-shift start-zonal-shift' \
    'aws arc-zonal-shift cancel-zonal-shift' 'aws fis start-experiment' 'aws fis stop-experiment' 'aws sns publish' 'kubectl drain' 'kubectl .*delete pod' 'kubectl delete nodeclaims'; do
    said "it shows $call" "^$call"
done
[[ ! -s "$ST/calls" && ! -s "$ST/curl" ]] && ok "and calls nothing" || bad "a dry run called something"

# The restore drill's dry run, for its AWS calls (test-restore-drill.sh runs
# the drill itself).
state 0
RC=0
PATH="$WORK/bin:$PATH" AWS_REGION=eu-south-1 SOURCE_DB=trovato SOURCE_BUCKET=files DRILL_BUCKET=drill-files DB_SUBNET_GROUP=g DB_SECURITY_GROUP=sg \
    DB_PARAMETER_GROUP=pg DB_NAME=site PGUSER=o PGPASSWORD=owner-secret APP_USER=a APP_PASSWORD=app-secret MORNING_TOPIC_ARN=arn:morning \
    "$HERE/restore-drill.sh" --dry-run >"$ST/out" 2>&1 || RC=$?
passed "a dry run of the restore drill"
for call in 'aws rds restore-db-instance-to-point-in-time .*--target-db-instance-identifier drill-' 'aws rds delete-db-instance --db-instance-identifier drill-' \
    'aws s3api list-object-versions --bucket files' 'aws s3api copy-object --bucket drill-files' 'aws s3 rm s3://drill-files' 'aws sns publish'; do
    said "it shows $call" "^$call"
done
[[ ! -s "$ST/calls" ]] && ok "and calls nothing" || bad "the restore drill's dry run called something"
if grep -q "secret" "$ST/out"; then bad "the restore drill's dry run shows a password"; else ok "and shows no password"; fi

# The restore drill, stopped while the copy is still being made: the copy goes.
state 0
mkdir "$ST/bin"
cat >"$ST/bin/aws" <<'SH'
#!/usr/bin/env bash
echo "aws $*" >>"$ST/calls"
case "$1 $2" in
    "rds describe-db-instances")
        case "$*" in
            *starts_with*) cat "$ST/others" 2>/dev/null; [[ ! -s "$ST/copy" ]] || echo "$(cat "$ST/copy") creating" ;;
            *query*Endpoint*) echo copy.example ;;
            *) jq -n --argjson old "$(cat "$ST/lag" 2>/dev/null || echo 0)" '{DBInstanceClass: "db.t4g.small", LatestRestorableTime: (now - $old | floor | todate)}' ;;
        esac ;;
    "rds restore-db-instance-to-point-in-time") all="$*"; id="${all#*--target-db-instance-identifier }"; echo "${id%% *}" >"$ST/copy" ;;
    "rds wait") [[ ! -e "$ST/ready" ]] || exit 0; echo $$ >"$ST/hangs"; exec sleep 300 ;;
    "rds delete-db-instance")
        # Refused once, as one that is still being made may be.
        if [[ ! -e "$ST/refused" ]]; then : >"$ST/refused"; exit 254; fi
        : >"$ST/copy" ;;
esac
SH
# GNU date's -d, which the drill's image has and macOS does not.
cat >"$ST/bin/date" <<'SH'
#!/usr/bin/env bash
if [[ "$*" != *" -d "* ]] || /bin/date -d @0 >/dev/null 2>&1; then exec /bin/date "$@"; fi
case "$3" in
    @*) exec /bin/date -u -r "${3#@}" "$4" ;;
    *) exec /bin/date -j -u -f %Y-%m-%dT%H:%M:%SZ "$3" "$4" ;;
esac
SH
# The copy's database takes no statement: a run that gets this far ends here.
printf '#!/bin/sh\nexit 1\n' >"$ST/bin/psql"
real_jq="$(command -v jq)"
# shellcheck disable=SC2016 # expanded when it runs
printf '#!/bin/sh\necho "jq $*" >>"$ST/argv"\nexec "%s" "$@"\n' "$real_jq" >"$ST/bin/jq"
chmod +x "$ST/bin"/*
fakes="$ST/bin"
RC=0
PATH="$ST/bin:$PATH" RETRY_SECS=0 SHARE="$ST" AWS_REGION=eu-south-1 SOURCE_DB=trovato SOURCE_BUCKET=files DRILL_BUCKET=drill-files DB_SUBNET_GROUP=g \
    DB_SECURITY_GROUP=sg DB_PARAMETER_GROUP=pg DB_NAME=site PGUSER=o PGPASSWORD=p APP_USER=a APP_PASSWORD=p MORNING_TOPIC_ARN=arn:morning \
    "$HERE/restore-drill.sh" >"$ST/out" 2>&1 &
pid=$!
for _ in $(seq 150); do
    if [[ -s "$ST/hangs" ]] || ! kill -0 "$pid" 2>/dev/null; then break; fi
    sleep 0.2
done
kill -TERM "$pid" 2>/dev/null || true
wait "$pid" || RC=$?
failed "a restore drill stopped half way fails"
[[ -e "$ST/copy" && ! -s "$ST/copy" ]] && ok "and deletes the copy it was making, asking again when refused" || { bad "it left the copy"; sed 's/^/     /' "$ST/out"; }
called "and says so in the morning" "aws sns publish"
if kill -0 "$(cat "$ST/hangs")" 2>/dev/null; then bad "what it waited for goes on"; else ok "and ends what it waited for"; fi

# Up to the copy's first statement, on what other drills left behind.
restore() { # restore <seconds the backups lag> <describe-db-instances' other answer>
    state 0
    : >"$ST/ready"; : >"$ST/refused"
    echo "$1" >"$ST/lag"
    [[ -z "$2" ]] || printf '%s\n' "$2" >"$ST/others"
    RC=0
    PATH="$fakes:$PATH" RETRY_SECS=0 SHARE="$ST" AWS_REGION=eu-south-1 SOURCE_DB=trovato SOURCE_BUCKET=files DRILL_BUCKET=drill-files DB_SUBNET_GROUP=g \
        DB_SECURITY_GROUP=sg DB_PARAMETER_GROUP=pg DB_NAME=site PGUSER=o PGPASSWORD='owner/secret' APP_USER=a APP_PASSWORD='app/secret' MORNING_TOPIC_ARN=arn:morning \
        "$HERE/restore-drill.sh" >"$ST/out" 2>&1 || RC=$?
}
restore 60 "drill-20200101000000 available"
called "a copy an old drill left is deleted" "delete-db-instance --db-instance-identifier drill-20200101000000"
called "only what carries a drill's tag is looked at" "TagList[?Key=='trovato:drill' && Value=='restore']"
called "then the copy is made" "restore-db-instance-to-point-in-time"
[[ -e "$ST/copy" && ! -s "$ST/copy" ]] && ok "and deleted" || bad "the copy stayed"
if grep -qE '(owner|app)(/|%2F)secret' "$ST/argv" "$ST/calls" "$ST/out"; then bad "a database password is on a command line or in the output"; else ok "the database passwords are on no command line"; fi
said "a fresh recovery point is within the target" '^ok   recovery point: [0-9]+ s ago \(target 300 s\)$'
restore 420 ""
said "one late upload is said to be over the target" '^note recovery point: 42[0-9] s ago, OVER the target of 300 s'
restore 700 ""
said "two are a failure" '^FAIL recovery point: 70[0-9] s ago'
young="drill-$(date -u +%Y%m%d%H%M%S)"
restore 60 "$young available"
failed "beside another drill's copy it does not start"
not_called "and deletes neither that copy nor its files" 'delete-db-instance|s3 rm|restore-db-instance'
said "and names it" "^$young is less than four hours old"

echo
if [[ "$FAILS" -ne 0 ]]; then echo "$FAILS check(s) failed"; exit 1; fi
echo "drills: all checks passed"
