#!/usr/bin/env bash
# The failover drills (design decision 20 (part 3)): break one part of the
# running platform on purpose, under a steady load of page views, admin pages
# and writes, and check that it heals by itself within that part's budget.
#
#   failover-drill.sh database         # RDS fails over to its standby
#   failover-drill.sh cache            # Valkey fails over to its replica
#   failover-drill.sh zone-planned     # one zone is shifted away from and drained
#   failover-drill.sh zone-unplanned   # one zone loses its network, unannounced
#   failover-drill.sh pod              # a server is killed
#   failover-drill.sh node             # a node goes, with the servers on it
#   failover-drill.sh all              # each of them, one after another
#   failover-drill.sh all --dry-run    # print every call that changes something
#                                      # and every AWS call, and make none
#
# Runs monthly in the cluster, as the CronJob failover-drill of the namespace
# trovato-drill (kubernetes/drills/failover.yaml; setup-drills.sh sets the
# variables read below). To run one by hand, start it from that CronJob:
#
#   kubectl --context trovato -n trovato-drill create job --from=cronjob/failover-drill drill-now
#
# Asleep there is nothing to fail over to, so it changes nothing and says so.
# Before each drill the site must be serving everything; it never starts on a
# site that is already failing. It undoes what it did (the shift, the cordons,
# the experiment) however it ends. A failed drill is a message on the morning
# topic, never a page.
# shellcheck disable=SC2329 # until_ok calls its conditions by name
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }
dry=no what=""
for arg in "$@"; do
    case "$arg" in
        --dry-run) dry=yes ;;
        database | cache | zone-planned | zone-unplanned | pod | node | all) what="$arg" ;;
        *) die "unknown argument $arg (see the top of this script)" ;;
    esac
done
[[ -n "$what" ]] || die "usage: $(basename "$0") database|cache|zone-planned|zone-unplanned|pod|node|all [--dry-run]"
for tool in aws jq awk; do command -v "$tool" >/dev/null 2>&1 || die "$tool is needed"; done
if [[ "$dry" == yes ]]; then
    exec 2>&1
    AWS_REGION="${AWS_REGION:-eu-south-1}" SOURCE_DB="${SOURCE_DB:-trovato}" CACHE_GROUP="${CACHE_GROUP:-trovato}" SITE="${SITE:-<site>}"
    CLUSTER_ARN="${CLUSTER_ARN:-arn:aws:eks:eu-south-1:<account>:cluster/trovato}" MORNING_TOPIC_ARN="${MORNING_TOPIC_ARN:-arn:aws:sns:eu-south-1:<account>:trovato-morning}"
    FIS_TEMPLATES="${FIS_TEMPLATES:-"{\"eu-south-1a\":\"<template>\",\"eu-south-1b\":\"<template>\",\"eu-south-1c\":\"<template>\"}"}"
    LOAD_HOST="${LOAD_HOST:-<host>}" LOAD_TOKEN=""
else
    for tool in kubectl curl; do command -v "$tool" >/dev/null 2>&1 || die "$tool is needed"; done
    for v in AWS_REGION SOURCE_DB CACHE_GROUP SITE CLUSTER_ARN MORNING_TOPIC_ARN FIS_TEMPLATES LOAD_HOST LOAD_TOKEN; do
        [[ -n "${!v:-}" ]] || die "$v is not set (setup-drills.sh)"
    done
fi
export AWS_REGION AWS_PAGER=""

# Admin pages and writes: the latency SLO (decision 11).
P95_MS="${P95_MS:-1000}"
# Budgets, in seconds from the first failed request to the last; stated and
# justified in the design, decision 20. A test shortens the waits.
budget() {
    case "$1" in
        database) echo "${BUDGET_DATABASE:-150}" ;;
        cache) echo "${BUDGET_CACHE:-60}" ;;
        zone-planned) echo 0 ;;
        zone-unplanned) echo "${BUDGET_ZONE_UNPLANNED:-90}" ;;
        pod) echo "${BUDGET_POD:-15}" ;;
        node) echo "${BUDGET_NODE:-60}" ;;
    esac
}
# The least the site must go on serving while a zone is emptied, in requests a
# second: launch traffic at ten times its average (decision 20).
LAUNCH_RATE="${LAUNCH_RATE:-4}"
STEADY="${STEADY_SECS:-30}"   # served before the break, and after the heal
POLL="${POLL_SECS:-5}"
PACE="${PACE_SECS:-0.5}"
SERVERS=app.kubernetes.io/name=trovato,app.kubernetes.io/component=server

work="$(mktemp -d)"
chmod 700 "$work"
workers=() cordoned=() shift_id="" experiment="" least=""
FAILS=0

show() { printf '%s' "$1"; shift; printf ' %q' "$@"; echo; }
cloud() { if [[ "$dry" == yes ]]; then show aws "$@"; else aws "$@"; fi; }
k() { command kubectl ${KUBE_CONTEXT:+--context "$KUBE_CONTEXT"} "$@"; }
change() { if [[ "$dry" == yes ]]; then show kubectl "$@"; else k "$@"; fi; }
# A read whose answer the drill goes by: in a dry run the call is shown and the
# answer is an example.
ask() { # ask <example> <aws arguments>
    local example="$1"; shift
    if [[ "$dry" == yes ]]; then show aws "$@" >&2; printf '%s\n' "$example"; else aws "$@"; fi
}
pause() { [[ "$dry" == yes ]] || sleep "$1"; }
# Bash runs a trap only once the command it waits for has ended, and this
# script is stopped by a signal to itself alone (a deleted Job): a drain, which
# may take longer than the grace period, runs beside it.
child=""
slow_change() {
    local rc=0
    if [[ "$dry" == yes ]]; then change "$@"; return; fi
    kubectl ${KUBE_CONTEXT:+--context "$KUBE_CONTEXT"} "$@" &
    child=$!
    wait "$child" || rc=$?
    child=""
    return "$rc"
}

# ── the load ────────────────────────────────────────────────────────────────
# Straight to the load balancer, past Cloudflare's cache: "<second> <kind>
# <ok|failed> <milliseconds> <status>" a request.
request() { # request <kind> <wanted status> <path> [curl options]
    local kind="$1" want="$2" path="$3" at out code ms result=failed whole=yes
    shift 3
    at="$(date +%s)"
    # The right status on an answer that was cut short is a failure too.
    out="$(curl -sS --config "$work/curl.$kind" --max-time 5 -o "${BODY:-/dev/null}" -w '%{http_code} %{time_total}' "$@" "https://$LOAD_HOST$path" 2>/dev/null)" || whole=no
    code="${out%% *}"
    ms="$(awk -v s="${out##* }" 'BEGIN { printf "%d", s * 1000 }')"
    [[ "$code" == "$want" && "$whole" == yes ]] && result=ok
    [[ "$whole" == yes || "$code" != "$want" ]] || code="$code-cut-short"
    echo "$at $kind $result $ms ${code:-000}" >>"$work/log"
    [[ "$result" == ok ]]
}
reader() { while :; do request read 200 / || true; sleep "$PACE"; done; }
admin() { while :; do request admin 200 /admin/people || true; sleep "$PACE"; done; }
# A write that leaves nothing behind: make a token, revoke it. The API allows
# an account 100 calls a minute.
writer() {
    local id
    export BODY="$work/made"
    while :; do
        if request write 201 /api/v1/tokens -X POST -H 'Content-Type: application/json' \
            --data '{"name":"failover drill","scopes":["content:read"],"expires_in_days":1}'; then
            id="$(jq -r '.id // empty' "$work/made" 2>/dev/null)" || id=""
            if [[ -n "$id" ]]; then
                request write 204 "/api/v1/tokens/$id" -X DELETE || true
            else
                echo "$(date +%s) write failed 0 201-without-a-token" >>"$work/log"
            fi
        fi
        sleep "${WRITE_PACE_SECS:-2}"
    done
}
# Tokens whose revoking failed while the site was away.
sweep() {
    local id
    curl -sS --config "$work/curl.write" --max-time 20 "https://$LOAD_HOST/api/v1/tokens" 2>/dev/null |
        jq -r '.data[]? | select(.name == "failover drill") | .id' 2>/dev/null | while read -r id; do
        curl -sS --config "$work/curl.write" --max-time 20 -o /dev/null -X DELETE "https://$LOAD_HOST/api/v1/tokens/$id" 2>/dev/null || true
    done || true
}
load_start() {
    [[ "$dry" == no ]] || return 0
    : >"$work/log"
    reader & workers+=($!)
    reader & workers+=($!)
    admin & workers+=($!)
    writer & workers+=($!)
}
load_stop() {
    [[ "${#workers[@]}" -gt 0 ]] || return 0
    kill "${workers[@]}" 2>/dev/null || true
    wait "${workers[@]}" 2>/dev/null || true
    workers=()
    sweep
}
failed_since() { awk -v s="$1" '$1 >= s && $3 == "failed" { n++ } END { print n + 0 }' "$work/log"; }
# No failure says little about a load that has stopped: each kind was served.
served_since() { awk -v s="$1" '$1 >= s && $3 == "ok" { ok[$2] = 1 } END { exit !(ok["read"] && ok["admin"] && ok["write"]) }' "$work/log"; }

# ── what is there ───────────────────────────────────────────────────────────
database() {
    ask '{"MultiAZ":true,"DBInstanceStatus":"available","AvailabilityZone":"eu-south-1a"}' \
        rds describe-db-instances --db-instance-identifier "$SOURCE_DB" --query 'DBInstances[0]' --output json
}
cache() {
    ask '{"Status":"available","AutomaticFailover":"enabled","NodeGroups":[{"NodeGroupId":"0001","NodeGroupMembers":[{"CacheClusterId":"trovato-001","CurrentRole":"primary","PreferredAvailabilityZone":"eu-south-1b"},{"CacheClusterId":"trovato-002","CurrentRole":"replica","PreferredAvailabilityZone":"eu-south-1a"}]}]}' \
        elasticache describe-replication-groups --replication-group-id "$CACHE_GROUP" --query 'ReplicationGroups[0]' --output json
}
cache_primary() { jq -r '.NodeGroups[0].NodeGroupMembers[] | select(.CurrentRole == "primary") | .CacheClusterId'; }
# Each server and the zone it stands in: "<pod> <node> <zone> <zone id>".
servers() {
    if [[ "$dry" == yes ]]; then
        printf 'trovato-a node-a eu-south-1a eus1-az1\ntrovato-b node-b eu-south-1b eus1-az2\ntrovato-c node-c eu-south-1c eus1-az3\n'
        return
    fi
    jq -rn --argjson nodes "$(k get nodes -o json)" --argjson pods "$(k -n "$SITE" get pods -l "$SERVERS" -o json)" '
        ($nodes.items | map({key: .metadata.name, value: .metadata.labels}) | from_entries) as $n
        | $pods.items[] | select(.metadata.deletionTimestamp == null and .spec.nodeName != null)
        | [.metadata.name, .spec.nodeName, $n[.spec.nodeName]["topology.kubernetes.io/zone"], $n[.spec.nodeName]["topology.k8s.aws/zone-id"]] | join(" ")'
}
# Where this script itself runs, which it must not break.
own_node="${NODE_NAME:-}"
own_zone() { [[ -z "$own_node" || "$dry" == yes ]] || k get node "$own_node" -o json | jq -er '.metadata.labels["topology.kubernetes.io/zone"]'; }
nodes_in() { # nodes_in <zone>: "<node> <open|closed>", closed when it is cordoned already
    if [[ "$dry" == yes ]]; then echo "node-in-$1 open"; return; fi
    k get nodes -l "topology.kubernetes.io/zone=$1" -o json | jq -r '.items[] | "\(.metadata.name) \(if .spec.unschedulable then "closed" else "open" end)"'
}
# Closed to new pods until heal, unless it was closed before the drill: that is
# someone's own doing, and stays. Noted first: a cordon that fails half way is
# undone too.
close_node() { # close_node <node> <open|closed>
    [[ "$2" == open ]] || return 0
    cordoned+=("$1")
    change cordon "$1"
}
all_ready() {
    k -n "$SITE" get deployment trovato -o json |
        jq -e '.status as $s | (.spec.replicas // 1) as $want | $s.observedGeneration == .metadata.generation and ($s.readyReplicas // 0) == $want and ($s.replicas // 0) == $want and ($s.unavailableReplicas // 0) == 0' >/dev/null
}
# No server stands in a zone, and the others are all there. A cluster that does
# not answer is not an empty zone.
none_in() { # none_in <zone>
    local now
    now="$(servers)" && [[ -n "$now" ]] || return 1
    awk -v z="$1" '$3 == z { found = 1 } END { exit found }' <<<"$now" && all_ready
}
# The most servers the site may have: what two zones must hold.
at_most() { [[ "$(k -n "$SITE" get deployment trovato -o json | jq '.spec.replicas // 1')" == "$1" ]] && all_ready; }
fill_up() {
    local sizes most
    if [[ "$dry" == yes ]]; then
        change -n "$SITE" patch hpa trovato --type merge -p '{"spec":{"minReplicas":<most>}}'
        least="<least>"
        return
    fi
    sizes="$(k -n "$SITE" get hpa trovato -o json | jq -er '"\(.spec.minReplicas // 1) \(.spec.maxReplicas)"')" || { echo "     how many servers the site may have could not be read"; return 1; }
    read -r least most <<<"$sizes"
    change -n "$SITE" patch hpa trovato --type merge -p "{\"spec\":{\"minReplicas\":$most}}" >/dev/null || return 1
    until_ok 900 "all $most servers the site may have are up" at_most "$most"
}
pending() { k -n "$SITE" get pods -l "$SERVERS" --field-selector=status.phase=Pending -o name | grep -c . || true; }
# until <seconds> <what> <command>
until_ok() {
    local limit="$1" name="$2" start
    shift 2
    [[ "$dry" == no ]] || return 0
    start="$(date +%s)"
    until "$@"; do
        if (($(date +%s) - start > limit)); then echo "     not within $limit s: $name"; return 1; fi
        sleep "$POLL"
    done
}

# ── breaking one part, and waiting until it is whole again ─────────────────
# Each returns once the platform is whole, or fails.
break_database() {
    local before
    before="$(database | jq -r '.AvailabilityZone // empty')"
    [[ -n "$before" ]] || { echo "     where the database is could not be read"; return 1; }
    cloud rds reboot-db-instance --db-instance-identifier "$SOURCE_DB" --force-failover >/dev/null || return 1
    [[ "$dry" == no ]] || show aws rds reboot-db-instance --db-instance-identifier "$SOURCE_DB" --force-failover
    moved() { database | jq -e --arg b "$before" '.DBInstanceStatus == "available" and .AvailabilityZone != $b' >/dev/null; }
    until_ok 900 "the database is available in another zone than $before" moved
}
break_cache() {
    local before
    before="$(cache | cache_primary)"
    [[ -n "$before" ]] || { echo "     which Valkey node is the primary could not be read"; return 1; }
    [[ "$dry" == no ]] || show aws elasticache test-failover --replication-group-id "$CACHE_GROUP" --node-group-id 0001
    cloud elasticache test-failover --replication-group-id "$CACHE_GROUP" --node-group-id 0001 >/dev/null || return 1
    moved() { cache | jq -e --arg b "$before" '.Status == "available" and ([.NodeGroups[0].NodeGroupMembers[] | select(.CurrentRole == "primary") | .CacheClusterId] | length == 1 and .[0] != $b)' >/dev/null; }
    until_ok 1200 "Valkey has a primary other than $before, and its replica back" moved
}
break_zone_planned() {
    local own zone id node was nodes
    own="$(own_zone)" || { echo "     this drill's own zone could not be read"; return 1; }
    read -r _ _ zone id <<<"$(servers | awk -v own="$own" '$3 != own' | head -n 1)"
    [[ -n "$zone" ]] || { echo "     no zone to drain: no server stands outside this drill's own zone"; return 1; }
    nodes="$(nodes_in "$zone")" && [[ -n "$nodes" ]] || { echo "     the nodes of $zone could not be read"; return 1; }
    echo "     away from $zone ($id)"
    if [[ "$dry" == yes ]]; then
        cloud arc-zonal-shift start-zonal-shift --resource-identifier "$CLUSTER_ARN" --away-from "$id" --expires-in 1h --comment "failover drill"
        shift_id="<shift>"
    else
        shift_id="$(aws arc-zonal-shift start-zonal-shift --resource-identifier "$CLUSTER_ARN" --away-from "$id" --expires-in 1h --comment "failover drill" --query zonalShiftId --output text)" || return 1
    fi
    while read -r node was; do
        close_node "$node" "$was" || return 1
    done <<<"$nodes"
    # One at a time: the disruption budget lets one server of a site go at once.
    while read -r node _; do
        slow_change drain "$node" --ignore-daemonsets --delete-emptydir-data --timeout=10m </dev/null || { two_zones; return 1; }
    done <<<"$nodes"
    [[ "$dry" == no ]] || return 0
    until_ok "${REPLACE_SECS:-600}" "every server ready in the other two zones" none_in "$zone" || { two_zones; return 1; }
}
# Why a zone's servers are not back: nowhere to stand is a matter of size.
two_zones() {
    [[ "$(pending)" == 0 ]] || echo "     a server is left pending: two zones do not carry the load"
}
break_zone_unplanned() {
    local own db vk zone="" z template state want
    # Without these it could cut off itself, or the database's primary.
    own="$(own_zone)" || { echo "     this drill's own zone could not be read"; return 1; }
    db="$(database | jq -er .AvailabilityZone)" || { echo "     the zone of the database's primary could not be read"; return 1; }
    vk="$(cache | jq -er '.NodeGroups[0].NodeGroupMembers[] | select(.CurrentRole == "primary") | .PreferredAvailabilityZone')" || { echo "     the zone of Valkey's primary could not be read"; return 1; }
    # The database and Valkey have drills of their own, so a zone holding
    # neither primary is taken when there is one; else Valkey's.
    for z in $(servers | awk '{ print $3 }' | sort -u); do
        [[ "$z" != "$own" && "$z" != "$db" ]] || continue
        [[ -z "$zone" || "$z" != "$vk" ]] && zone="$z"
    done
    [[ -n "$zone" ]] || { echo "     no zone to cut off: each holds the database's primary or this drill"; return 1; }
    template="$(jq -r --arg z "$zone" '.[$z] // empty' <<<"$FIS_TEMPLATES")"
    [[ -n "$template" || "$dry" == no ]] || template="<template>"
    [[ -n "$template" ]] || { echo "     no experiment template for $zone"; return 1; }
    [[ "$dry" == yes ]] || want="$(k -n "$SITE" get deployment trovato -o json | jq '.spec.replicas // 1')"
    [[ "$dry" == yes || "$want" =~ ^[0-9]+$ ]] || { echo "     how many servers there are could not be read"; return 1; }
    echo "     cutting $zone off"
    if [[ "$dry" == yes ]]; then
        cloud fis start-experiment --experiment-template-id "$template"
        cloud fis get-experiment --id '<experiment>' --query experiment.state.status --output text
        experiment="<experiment>"
        return 0
    fi
    experiment="$(aws fis start-experiment --experiment-template-id "$template" --query experiment.id --output text)" || return 1
    # While the zone is still away, its servers must be back in the others.
    elsewhere() { [[ "$(servers | awk -v z="$zone" '$3 != z' | wc -l)" -ge "$1" ]] && [[ "$(ready_outside "$zone")" -ge "$1" ]]; }
    until_ok 330 "every server replaced in the other two zones while $zone is away" elsewhere "$want" || { two_zones; return 1; }
    ended() { state="$(aws fis get-experiment --id "$experiment" --query experiment.state.status --output text)"; [[ "$state" =~ ^(completed|failed|stopped|cancelled)$ ]]; }
    until_ok 900 "the experiment ends" ended || return 1
    experiment=""
    [[ "$state" == completed ]] || { echo "     the experiment $state"; return 1; }
    until_ok 600 "every server ready" all_ready
}
ready_outside() { # ready_outside <zone>
    local ready
    ready="$(k -n "$SITE" get pods -l "$SERVERS" -o json | jq -r '.items[] | select(.metadata.deletionTimestamp == null and any(.status.conditions[]?; .type == "Ready" and .status == "True")) | .metadata.name' | tr "\n" " ")"
    servers | awk -v z="$1" -v ready="$ready" 'BEGIN { n = split(ready, r, " "); for (i = 1; i <= n; i++) is[r[i]] = 1 } $3 != z && $1 in is { c++ } END { print c + 0 }'
}
break_pod() {
    local pod
    pod="$(servers | awk 'NR == 1 { print $1 }')"
    [[ -n "$pod" ]] || return 1
    echo "     killing $pod"
    change -n "$SITE" delete pod "$pod" --grace-period=0 --force --wait=false || return 1
    pause "$POLL"
    until_ok 600 "every server ready" all_ready
}
break_node() {
    local node pod claim was
    node="$(servers | awk -v own="$own_node" '$2 != own { print $2; exit }')"
    [[ -n "$node" ]] || { echo "     every server is on this drill's own node"; return 1; }
    echo "     killing $node"
    if [[ "$dry" == yes ]]; then claim='<nodeclaim>' was=open; else
        was="$(k get node "$node" -o json | jq -r 'if .spec.unschedulable then "closed" else "open" end')" || return 1
        claim="$(k get nodeclaims.karpenter.sh -o json | jq -r --arg n "$node" '.items[] | select(.status.nodeName == $n) | .metadata.name')"
    fi
    [[ -n "$claim" ]] || { echo "     $node has no NodeClaim"; return 1; }
    # Every server on it at once, with no grace, then the machine: a managed
    # node's instance cannot be stopped from outside (decision 20).
    close_node "$node" "$was" || return 1
    while read -r pod; do
        change -n "$SITE" delete pod "$pod" --grace-period=0 --force --wait=false || return 1
    done <<<"$(servers | awk -v n="$node" '$2 == n { print $1 }')"
    change delete nodeclaims.karpenter.sh "$claim" --wait=false || return 1
    pause "$POLL"
    # The machine itself goes too, and what it carried stands elsewhere.
    replaced() {
        local claims now
        claims="$(k get nodeclaims.karpenter.sh -o json)" && now="$(servers)" && [[ -n "$now" ]] || return 1
        jq -e --arg c "$claim" 'all(.items[]; .metadata.name != $c)' <<<"$claims" >/dev/null &&
            awk -v n="$node" '$2 == n { found = 1 } END { exit found }' <<<"$now" && all_ready
    }
    until_ok "${REPLACE_NODE_SECS:-900}" "the machine is gone and every server ready on another" replaced
}

# ── undoing it, however the drill ends ──────────────────────────────────────
heal() {
    local node
    if [[ -n "$experiment" ]]; then
        # Only when the drill ends before the experiment does.
        if [[ "$dry" == yes ]]; then cloud fis stop-experiment --id "$experiment"; else aws fis stop-experiment --id "$experiment" >/dev/null 2>&1 || true; fi
        experiment=""
    fi
    for node in ${cordoned[@]+"${cordoned[@]}"}; do
        # Drained nodes are often gone by now.
        change uncordon "$node" 2>/dev/null || true
    done
    cordoned=()
    if [[ -n "$shift_id" ]]; then
        cloud arc-zonal-shift cancel-zonal-shift --zonal-shift-id "$shift_id" || echo "     the zonal shift was not cancelled; it ends by itself within the hour"
        shift_id=""
    fi
    if [[ -n "$least" ]]; then
        change -n "$SITE" patch hpa trovato --type merge -p "{\"spec\":{\"minReplicas\":$least}}" >/dev/null || echo "     the site keeps its most servers: apply its 80-scaling.yaml again"
        least=""
    fi
}
finish() {
    local rc=$?
    trap - EXIT TERM INT
    set +e
    [[ -z "$child" ]] || kill "$child" 2>/dev/null
    # What it broke first: the load's own clean up can wait.
    heal
    load_stop
    rm -rf "$work"
    if [[ "$dry" == yes ]]; then echo "on a failure, also:"; fi
    if [[ "$rc" -ne 0 || "$dry" == yes ]]; then
        [[ "$dry" == yes ]] && show aws sns publish --topic-arn "$MORNING_TOPIC_ARN" --subject "Trovato: a failover drill failed" --message "<what failed>"
        cloud sns publish --topic-arn "$MORNING_TOPIC_ARN" --subject "Trovato: a failover drill failed" \
            --message "The monthly failover drill ($what) of $SITE did not pass. The drill has undone what it did. What failed: kubectl -n trovato-drill logs job/${JOB_NAME:-failover-drill}. What to do: deploy/aws/README.md, The drills." >/dev/null ||
            echo "FAIL the morning message was not sent"
    fi
    exit "$rc"
}
trap finish EXIT
trap 'exit 143' TERM INT

# ── one drill ───────────────────────────────────────────────────────────────
drill() {
    local name="$1" allowed began broke mended rc=0 line before ended
    allowed="$(budget "$name")"
    echo "== $name (budget: $allowed s of failed requests)"
    if [[ "$dry" == no ]]; then
        until_ok 900 "the site is whole before the drill" all_ready || { result "$name" "not run: the site was not whole"; return 1; }
    fi
    if [[ "$name" == zone-* ]]; then
        fill_up || { two_zones; heal; result "$name" "not run: the site did not reach its most servers"; return 1; }
    fi
    if [[ "$dry" == no ]]; then
        load_start
        began="$(date +%s)"
        sleep "$STEADY"
        if ! until_ok "${SERVED_SECS:-60}" "page views, admin pages and writes are all served" served_since "$began" || [[ "$(failed_since "$began")" -gt 0 ]]; then
            load_stop
            heal
            before="$(failed_since "$began")"
            awk '$3 == "failed" { print "     " $2 " answered " $5 }' "$work/log" | sort | uniq -c | head -n 5
            result "$name" "not run: $before requests failed before anything was broken (an expired drill token fails every admin page and write)"
            return 1
        fi
        broke="$(date +%s)"
    fi
    "break_${name//-/_}" || rc=1
    [[ "$name" == zone-planned ]] && heal
    [[ "$dry" == no ]] || { heal; return 0; }
    # Served for a while from here on without a failure, or it has not healed.
    mended="$(date +%s)"
    healed() {
        local since=$(($(date +%s) - STEADY))
        ((since >= mended)) && [[ "$(failed_since "$since")" == 0 ]] && served_since "$since"
    }
    until_ok "${HEALED_SECS:-600}" "$STEADY s of page views, admin pages and writes with no failure" healed || rc=1
    ended="$(date +%s)"
    load_stop
    heal
    # Seconds from the first failed request to the end of the last one.
    line="$(sort -n "$work/log" | awk -v from="$broke" -v to="$ended" '
        $1 >= from { n[$2]++; if ($3 == "failed") { bad[$2]++; if (!first) first = $1; e = $1 + int($4 / 1000) + 1; if (e > last) last = e } }
        END { printf "%d %d %d %d %d %d %d", (first ? last - first : 0), bad["read"], n["read"], bad["admin"], n["admin"], bad["write"], n["write"] }')"
    local away rb rn ab an wb wn p95 rate
    read -r away rb rn ab an wb wn <<<"$line"
    p95="$(awk -v from="$broke" '$1 >= from && $2 != "read" && $3 == "ok" { print $4 }' "$work/log" | sort -n | awk '{ v[NR] = $1 } END { print NR ? v[int((NR * 95 + 99) / 100)] : 0 }')"
    [[ "$away" -le "$allowed" ]] || rc=1
    if [[ "$name" == zone-planned ]]; then
        rate="$(awk -v from="$broke" -v to="$ended" '$1 >= from && $3 == "ok" { n++ } END { printf "%d", n / (to > from ? to - from : 1) }' "$work/log")"
        if [[ "$p95" -gt "$P95_MS" ]]; then echo "     95% of admin pages and writes within $p95 ms, over $P95_MS ms"; rc=1; fi
        if [[ "$rate" -lt "$LAUNCH_RATE" ]]; then echo "     $rate requests a second were served, under launch's $LAUNCH_RATE"; rc=1; fi
    fi
    result "$name" "$([[ "$rc" == 0 ]] && echo passed || echo FAILED): failed page views $rb/$rn, admin pages $ab/$an, writes $wb/$wn; recovered in $away s (budget $allowed s); 95% of admin pages and writes within $p95 ms"
    return "$rc"
}
result() {
    echo "   $1 $2"
    [[ -z "${RESULTS_CONFIGMAP:-}" ]] || k -n trovato-drill patch configmap "$RESULTS_CONFIGMAP" --type merge \
        -p "$(jq -nc --arg k "$(date -u +%Y%m%dT%H%M)-$1" --arg v "$2" '{data: {($k): $v}}')" >/dev/null || echo "     the result was not stored"
}

# ── the run ─────────────────────────────────────────────────────────────────
state="$(database)"
if [[ "$(jq -r .MultiAZ <<<"$state")" != true ]]; then
    echo "asleep: the database has no standby and the site one server, so nothing is drilled (deploy/aws/README.md, section 5)"
    exit 0
fi
if [[ "$dry" == no ]]; then
    alb="$(k -n "$SITE" get ingress trovato -o jsonpath='{.status.loadBalancer.ingress[0].hostname}')"
    [[ -n "$alb" ]] || die "$SITE has no load balancer"
    # The token stays out of every command line.
    printf 'connect-to = "%s:443:%s:443"\n' "$LOAD_HOST" "$alb" >"$work/curl.read"
    { cat "$work/curl.read"; printf 'header = "Authorization: Bearer %s"\n' "$LOAD_TOKEN"; } >"$work/curl.admin"
    cp "$work/curl.admin" "$work/curl.write"
    sweep
fi
targets=("$what")
[[ "$what" != all ]] || targets=(pod node cache database zone-planned zone-unplanned)
for target in "${targets[@]}"; do
    drill "$target" || FAILS=$((FAILS + 1))
done
echo
if [[ "$FAILS" -ne 0 ]]; then
    echo "failover drills: $FAILS of ${#targets[@]} failed"
    exit 1
fi
[[ "$dry" == yes ]] || echo "failover drills: ${#targets[@]} passed"
