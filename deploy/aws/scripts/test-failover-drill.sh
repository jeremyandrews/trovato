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
    "rds describe-db-instances") printf '{"MultiAZ":%s,"DBInstanceStatus":"available","AvailabilityZone":"%s"}\n' "$(cat "$ST/multi_az")" "$(cat "$ST/db_zone")" ;;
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
case "$*" in
    "get nodes -o json") jq -n '{items: [1, 2, 3 | {metadata: {name: "n\(.)", labels: {"topology.kubernetes.io/zone": "z\(.)", "topology.k8s.aws/zone-id": "id\(.)"}}}]}' ;;
    "get node n1 -o json") echo '{"metadata":{"labels":{"topology.kubernetes.io/zone":"z1"}}}' ;;
    "get nodes -l topology.kubernetes.io/zone="*) all="$*"; z="${all#*zone=z}"; echo "node/n${z%% *}" ;;
    *"get pods"*"status.phase=Pending"*) cat "$ST/pending" ;;
    *"get pods"*) jq -n --slurpfile on "$ST/pods" '{items: [$on[0][] | {metadata: {name: .[0]}, spec: {nodeName: .[1]}, status: {conditions: [{type: "Ready", status: "True"}]}}]}' ;;
    *"get deployment"*)
        ready=3
        [[ ! -s "$ST/pending" ]] || ! grep -q "^drain " "$ST/calls.drained" 2>/dev/null || ready=2
        jq -n --argjson ready "$ready" '{metadata: {generation: 1}, spec: {replicas: 3}, status: {observedGeneration: 1, replicas: 3, readyReplicas: $ready, unavailableReplicas: (3 - $ready)}}'
        ;;
    *"get ingress"*) printf 'alb.example' ;;
    "get nodeclaims"*) echo '{"items":[{"metadata":{"name":"claim-2"},"status":{"nodeName":"n2"}}]}' ;;
    "drain "*)
        echo "drain $*" >>"$ST/calls.drained"
        "$ST/break"
        # One whose pods will not leave: ended only by the drill.
        if [[ -e "$ST/hangs" ]]; then echo $$ >"$ST/hangs"; exec sleep 300; fi
        ;;
    *"delete pod"*) "$ST/break" ;;
esac
SH
# Fails while $ST/down holds a time that has not come.
cat >"$WORK/bin/curl" <<'SH'
#!/usr/bin/env bash
echo "curl $*" >>"$ST/curl"
all="$*"
[[ "$all" == *"-o "* ]] && { out="${all#*-o }"; out="${out%% *}"; }
if [[ -s "$ST/down" ]] && (($(date +%s) < $(cat "$ST/down"))); then printf '503 0.010'; exit 0; fi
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
    echo '[["p1","n1"],["p2","n2"],["p3","n3"]]' >"$ST/pods"
    echo '[["p1","n1"],["p3","n3"],["p4","n1"]]' >"$ST/pods_after"
    # shellcheck disable=SC2016 # expanded when it runs
    printf '#!/usr/bin/env bash\n[[ %s == 0 ]] || echo $(($(date +%%s) + %s)) >"$ST/down"\n' "$1" "$1" >"$ST/break"
    chmod +x "$ST/break"
}
drill() { # drill <args>: rc in $RC, output in $ST/out
    RC=0
    PATH="$WORK/bin:$PATH" STEADY_SECS=2 POLL_SECS=1 PACE_SECS=0.2 WRITE_PACE_SECS=0.2 REPLACE_SECS=3 NODE_NAME=n1 \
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
state 1; cut="$ST"; one "$cut" zone-unplanned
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
called "then uncordoned" "kubectl uncordon n2"
called "and the shift is cancelled" "cancel-zonal-shift --zonal-shift-id shift-1"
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
    'aws arc-zonal-shift cancel-zonal-shift' 'aws fis start-experiment' 'aws sns publish' 'kubectl drain' 'kubectl .*delete pod' 'kubectl delete nodeclaims'; do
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
            *starts_with*) [[ ! -s "$ST/copy" ]] || echo "$(cat "$ST/copy") creating" ;;
            *) jq -n --arg at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" '{DBInstanceClass: "db.t4g.small", LatestRestorableTime: $at}' ;;
        esac ;;
    "rds restore-db-instance-to-point-in-time") all="$*"; id="${all#*--target-db-instance-identifier }"; echo "${id%% *}" >"$ST/copy" ;;
    "rds wait") echo $$ >"$ST/hangs"; exec sleep 300 ;;
    "rds delete-db-instance")
        # Refused once, as one that is still being made may be.
        if [[ ! -e "$ST/refused" ]]; then : >"$ST/refused"; exit 254; fi
        : >"$ST/copy" ;;
esac
SH
# GNU date's -d, which the drill's image has.
cat >"$ST/bin/date" <<'SH'
#!/bin/sh
case "$*" in *" -d "*) exec /bin/date +%s ;; *) exec /bin/date "$@" ;; esac
SH
printf '#!/bin/sh\n' >"$ST/bin/psql"
chmod +x "$ST/bin"/*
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

echo
if [[ "$FAILS" -ne 0 ]]; then echo "$FAILS check(s) failed"; exit 1; fi
echo "drills: all checks passed"
