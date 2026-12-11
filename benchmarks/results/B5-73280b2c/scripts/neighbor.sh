#!/bin/bash
# Neighbor load on the EPYC hypervisor: its busy cores (node exporter
# 10.20.100.3:9100) minus kw1's busy cores, 5 minute average, from the
# cluster's Prometheus (read only, queried from inside the bench pod).
# Exits nonzero when a query returns nothing.
q() { "$(dirname "$0")/wb" "curl -s -g 'http://10.43.163.8:9090/api/v1/query' --data-urlencode 'query=$1'" | python3 -c 'import json,sys; r=json.load(sys.stdin)["data"]["result"]; print("%.1f" % float(r[0]["value"][1]) if r else "nan")'; }
host=$(q 'sum(rate(node_cpu_seconds_total{mode!="idle",mode!="steal",instance="10.20.100.3:9100"}[5m]))')
kw1=$(q 'sum(rate(node_cpu_seconds_total{mode!="idle",mode!="steal",instance="kw1.pozza"}[5m]))')
plex=$(q 'sum(rate(container_cpu_usage_seconds_total{namespace="plex",container!=""}[5m]))')
case "$host $kw1" in *nan*|" "*|*" ") echo "neighbor load unknown: host=$host kw1=$kw1"; exit 1 ;; esac
echo "$host $kw1 $plex" | awk '{printf "host_busy=%s kw1_busy=%s neighbor_load=%.1f plex=%s\n", $1, $2, $1-$2, $3}'
