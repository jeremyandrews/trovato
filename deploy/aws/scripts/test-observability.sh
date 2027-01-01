#!/usr/bin/env bash
# The alert rules and the collector, without Grafana Cloud or AWS: promtool
# runs the rules over made up outages and quiet nights; tofu plans them against
# a mocked Grafana; and the collector's own config runs in Alloy, over a file
# of a server's metrics, into a Prometheus asked what arrived. Needs docker,
# tofu, jq and curl.
#
#   deploy/aws/scripts/test-observability.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
AWS="$ROOT/deploy/aws"
TOFU="${TOFU:-tofu}"
PROMETHEUS="quay.io/prometheus/prometheus:v3.17.0@sha256:6f3b8b7ead4fb2d146b89503b5d244ee51dfa58316badee0fabbbca78c141438"
# The digest the cluster runs, from this repository's copy of it
# (.github/workflows/ci-image-mirror.yml).
ALLOY="${ALLOY_REGISTRY:-ghcr.io/jeremyandrews/ci-mirror}/$(sed -nE 's/^ +image: docker\.io\/grafana\/(alloy:.*)$/\1/p' "$AWS/kubernetes/observability/00-observability.yaml")"
WORK=$(mktemp -d)
RUN="trovato-observability-test-$$"
cleanup() {
    docker rm -f "$RUN-alloy" "$RUN-prometheus" >/dev/null 2>&1 || true
    docker network rm "$RUN" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT
# shellcheck source=../../../scripts/ci-retry.sh
source "$ROOT/scripts/ci-retry.sh"
retry "docker pull prometheus" docker pull -q "$PROMETHEUS" >/dev/null
retry "docker pull alloy" docker pull -q "$ALLOY" >/dev/null

FAILS=0
check() { # check <name> <command...>
    local name="$1"
    shift
    if "$@" >"$WORK/out" 2>&1; then echo "ok   $name"; else
        echo "FAIL $name"
        sed 's/^/     /' "$WORK/out"
        FAILS=$((FAILS + 1))
    fi
}
is() { # is <name> <got> <want>
    # shellcheck disable=SC2016 # the inner shell expands them
    check "$1" bash -c '[[ "$0" == "$1" ]] || { printf "got:  %s\nwant: %s\n" "$0" "$1"; exit 1; }' "$2" "$3"
}

check "the rules over outages, failovers and quiet nights" \
    docker run --rm -v "$AWS/observability":/w:ro -w /w/tests --entrypoint promtool "$PROMETHEUS" test rules rules.yaml

export TF_PLUGIN_CACHE_DIR="${TF_PLUGIN_CACHE_DIR:-$WORK/plugin-cache}" TF_DATA_DIR="$WORK/tofu"
mkdir -p "$TF_PLUGIN_CACHE_DIR"
retry "tofu init (observability)" "$TOFU" -chdir="$AWS/observability" init -backend=false -input=false -lockfile=readonly >/dev/null
check "what an apply would make in Grafana" "$TOFU" -chdir="$AWS/observability" test

# Every rule has its heading in the guide its link points to, and the other
# way round.
rules=$(sed -nE 's/^ +- alert: (.*)$/\1/p' "$AWS/observability/rules.yaml" | sort)
guide=$(sed -nE 's/^### ([A-Z][A-Za-z]+)$/\1/p' "$ROOT/docs/deployment/on-call.md" | sort)
is "the on call guide has each alert and no other" "$guide" "$rules"

INSTALL_JSON="$(cat "$AWS/scripts/testdata/install-output.json")" bash "$AWS/scripts/setup-observability.sh" --render "$WORK/rendered"
chmod -R a+rX "$WORK/rendered"
check "the collector's config, with a file per site" docker run --rm -v "$WORK/rendered/alloy":/c:ro "$ALLOY" validate --stability.level=experimental /c

# The collector itself: its config, with a file of metrics in place of a site.
mkdir -p "$WORK/collector" "$WORK/run" "$WORK/metrics"
cp "$AWS/kubernetes/observability/config.alloy" "$WORK/run/"
cat >"$WORK/run/test.alloy" <<'A'
prometheus.exporter.unix "file" {
  set_collectors = ["textfile"]
  textfile {
    directory = "/metrics"
  }
}
discovery.relabel "file" {
  targets = prometheus.exporter.unix.file.targets
  rule {
    replacement  = "trovato"
    target_label = "job"
  }
}
prometheus.scrape "file" {
  targets         = discovery.relabel.file.output
  scrape_interval = "2s"
  scrape_timeout  = "1s"
  forward_to      = [prometheus.relabel.keep.receiver]
}
A
cat >"$WORK/metrics/server.prom" <<'M'
# TYPE http_requests_total counter
http_requests_total{method="POST",path="/comment/{id}",status="303"} 3
http_requests_total{method="GET",path="/admin/content",status="200"} 5
http_requests_total{method="GET",path="/administrators",status="200"} 7
http_requests_total{method="GET",path="/item/{id}",status="200"} 9
http_requests_total{method="POST",path="/cron/{key}",status="200"} 11
http_requests_total{method="POST",path="/cron/status",status="403"} 13
http_requests_total{method="GET",path="/cron/status",status="200"} 15
http_requests_total{method="POST",path="/admin/reports/cron",status="303"} 17
# TYPE http_request_duration_seconds histogram
http_request_duration_seconds_bucket{method="POST",path="/x",status="303",le="0.512"} 1
http_request_duration_seconds_bucket{method="POST",path="/x",status="303",le="1.024"} 2
http_request_duration_seconds_bucket{method="POST",path="/x",status="303",le="+Inf"} 3
http_request_duration_seconds_sum{method="POST",path="/x",status="303"} 2.5
http_request_duration_seconds_count{method="POST",path="/x",status="303"} 3
http_request_duration_seconds_bucket{method="POST",path="/cron/{key}",status="200",le="1.024"} 6
http_request_duration_seconds_bucket{method="POST",path="/cron/{key}",status="200",le="+Inf"} 7
http_request_duration_seconds_sum{method="POST",path="/cron/{key}",status="200"} 9.5
http_request_duration_seconds_count{method="POST",path="/cron/{key}",status="200"} 7
# TYPE trovato_write_probe_ok gauge
trovato_write_probe_ok{store="files"} 1
# TYPE trovato_db_pool_size gauge
trovato_db_pool_size 10
M
printf 'http://%s-prometheus:9090/api/v1/write' "$RUN" >"$WORK/collector/url"
printf '1' >"$WORK/collector/user"
printf 'x' >"$WORK/collector/token"
chmod -R a+rX "$WORK"
docker network create "$RUN" >/dev/null
docker run -d --name "$RUN-prometheus" --network "$RUN" -p 127.0.0.1::9090 "$PROMETHEUS" \
    --config.file=/dev/null --web.enable-remote-write-receiver >/dev/null
docker run -d --name "$RUN-alloy" --network "$RUN" -v "$WORK/run":/etc/alloy:ro -v "$WORK/collector":/etc/collector:ro \
    -v "$WORK/metrics":/metrics:ro "$ALLOY" run --disable-reporting --storage.path=/tmp/data /etc/alloy >/dev/null
at="http://$(docker port "$RUN-prometheus" 9090 | head -1)"
ask() { curl -fsS --get "$at/api/v1/query" --data-urlencode "query=$1" | jq -r "$2"; }
for _ in $(seq 60); do
    [[ "$(ask 'trovato_write_probe_ok' '.data.result | length' 2>/dev/null || echo 0)" != 1 ]] || break
    sleep 1
done
all='[.data.result[] | "\(.metric.__name__) \(.metric.method // "")\(.metric.path // "") \(.metric.le // "")\(.metric.slo // "")"] | sort | join("; ")'
is "only what the rules read is sent, writes and the admin marked, and cron as itself" "$(ask '{job="trovato",__name__!="up",__name__!~"scrape_.+"}' "$all")" \
    "http_request_duration_seconds_bucket POST/cron/{key} +Infcron; http_request_duration_seconds_bucket POST/cron/{key} 1.024cron; http_request_duration_seconds_bucket POST/x +Infwrite; http_request_duration_seconds_bucket POST/x 1.024write; http_requests_total GET/admin/content write; http_requests_total POST/admin/reports/cron write; http_requests_total POST/comment/{id} write; http_requests_total POST/cron/status cron; http_requests_total POST/cron/{key} cron; trovato_write_probe_ok  "
is "and whether the server answered" "$(ask 'up{job="trovato"}' '.data.result[0].value[1]')" 1
((FAILS == 0)) || { docker logs "$RUN-alloy" 2>&1 | tail -20; echo "$FAILS check(s) failed"; exit 1; }
echo "all observability checks passed"
