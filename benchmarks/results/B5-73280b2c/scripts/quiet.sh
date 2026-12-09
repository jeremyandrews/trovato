#!/bin/bash
# Quiet node check (step 2). Prints a verdict line; exit 0 quiet, 1 not.
K=$(dirname "$0")/k
now=$(date -u +%FT%TZ); bad=""
taints=$($K get node kw1.pozza -o jsonpath='{.spec.taints}') || { echo "$now ERROR kubectl"; exit 2; }
echo "$taints" | grep -q minecraft && bad="$bad kw1-minecraft-taint;"
pods=$($K get pods -A -o wide --no-headers)
load=$(echo "$pods" | awk '$8 ~ /^kw[1-4]\.pozza$/ && $1 ~ /^goose-/ {print $1"/"$2"@"$8}')
[ -n "$load" ] && bad="$bad goose:$load;"
lab=$($K get pods -A -l role=load -o wide --no-headers 2>/dev/null | awk '$8 ~ /^kw[1-4]\.pozza$/ {print $1"/"$2"@"$8}')
[ -n "$lab" ] && bad="$bad role=load:$lab;"
kw1pods=$(echo "$pods" | awk '$8=="kw1.pozza" {print $1" "$2}')
top=$($K top pod -A --no-headers 2>/dev/null)
jelly=$(echo "$top" | grep -i jellyfin | awk '{print $1"/"$2"="$3}' | tr '\n' ' ')
while read ns name; do
  [ -z "$ns" ] && continue
  [ "$ns" = trovato-bench-b5 ] && continue
  echo "$name" | grep -qi jellyfin && continue
  owner=$($K get pod -n "$ns" "$name" -o jsonpath='{.metadata.ownerReferences[0].kind}')
  [ "$owner" = DaemonSet ] && continue
  cpu=$(echo "$top" | awk -v n="$ns" -v p="$name" '$1==n && $2==p {print $3}' | sed 's/m$//')
  [ -n "$cpu" ] && [ "$cpu" -gt 250 ] && bad="$bad busy:$ns/$name=${cpu}m;"
  others="$others $ns/$name=${cpu:-?}m"
done <<< "$kw1pods"
nb=$($(dirname "$0")/neighbor.sh)
nl=$(echo "$nb" | sed -E "s/.*neighbor_load=([0-9.]+).*/\1/")
awk -v n="$nl" "BEGIN{exit !(n+0 > 5)}" && bad="$bad neighbor_load>5;"
if [ -z "$bad" ]; then echo "$now QUIET kw1 taints=$taints; non-DS pods on kw1:${others:- none}; jellyfin:${jelly:-none running}; $nb"; exit 0
else echo "$now NOT QUIET:$bad jellyfin:${jelly:-none running}; $nb"; exit 1; fi
