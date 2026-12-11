#!/bin/bash
# Quiet node check (step 2). Prints a verdict line; exit 0 quiet, 1 not quiet,
# 2 when an observation it needs could not be made (never read as quiet).
# Pods are read as structured data (node from spec.nodeName), not from the
# columns of `-o wide`, whose RESTARTS cell ("2 (36d ago)") shifts them.
set -o pipefail
K=$(dirname "$0")/k
now=$(date -u +%FT%TZ); bad=""
fail() { echo "$now ERROR $*"; exit 2; }
taints=$($K get node kw1.pozza -o jsonpath='{.spec.taints}') || fail "kubectl get node"
echo "$taints" | grep -qi minecraft && bad="$bad kw1-minecraft-taint;"
# namespace, pod, node, owner kind, role label: one pod a line, tab separated
# so an empty field (no owner, no label) keeps its place.
pods=$($K get pods -A -o jsonpath='{range .items[*]}{.metadata.namespace}{"\t"}{.metadata.name}{"\t"}{.spec.nodeName}{"\t"}{.metadata.ownerReferences[0].kind}{"\t"}{.metadata.labels.role}{"\n"}{end}') ||
  fail "kubectl get pods"
[ -n "$pods" ] || fail "no pods listed"
load=$(echo "$pods" | awk -F'\t' '$3 ~ /^kw[1-4]\.pozza$/ && ($1 ~ /^goose-/ || $5 == "load") {print $1"/"$2"@"$3}')
[ -n "$load" ] && bad="$bad load-test:$load;"
mc=$(echo "$pods" | awk -F'\t' '$3 == "kw1.pozza" && tolower($1" "$2) ~ /minecraft/ {print $1"/"$2}')
[ -n "$mc" ] && bad="$bad minecraft-on-kw1:$mc;"
top=$($K top pod -A --no-headers) || fail "kubectl top pod"
jelly=$(echo "$top" | grep -i jellyfin | awk '{print $1"/"$2"="$3}' | tr '\n' ' ')
others=""
while IFS=$'\t' read -r ns name node owner role; do
  [ "$ns" = trovato-bench-b5 ] && continue
  [ "$owner" = DaemonSet ] && continue
  echo "$name" | grep -qi jellyfin && continue
  cpu=$(echo "$top" | awk -v n="$ns" -v p="$name" '$1==n && $2==p {print $3}' | sed 's/m$//')
  [ -n "$cpu" ] || fail "no CPU sample for $ns/$name on kw1"
  [ "$cpu" -gt 250 ] && bad="$bad busy:$ns/$name=${cpu}m;"
  others="$others $ns/$name=${cpu}m"
done < <(echo "$pods" | awk -F'\t' '$3 == "kw1.pozza"')
nb=$("$(dirname "$0")/neighbor.sh") || fail "neighbor load query"
nl=$(echo "$nb" | sed -nE "s/.*neighbor_load=([0-9.]+).*/\1/p")
[ -n "$nl" ] || fail "no neighbor load in: $nb"
# B5's own stricter rule: other guests on the hypervisor busy more than 5
# threads move the timings (see BASELINE.md, Noise and reruns).
awk -v n="$nl" "BEGIN{exit !(n+0 > 5)}" && bad="$bad neighbor_load>5;"
if [ -z "$bad" ]; then echo "$now QUIET kw1 taints=$taints; non-DS pods on kw1:${others:- none}; jellyfin:${jelly:-none running}; $nb"; exit 0
else echo "$now NOT QUIET:$bad jellyfin:${jelly:-none running}; $nb"; exit 1; fi
