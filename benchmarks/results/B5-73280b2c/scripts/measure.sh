#!/bin/bash
# B5: measure one scale point inside the workbench.
# Usage: measure.sh <scale> <db> <step>...
# Steps: start smoke warm-anonymous warm-admin cold-anonymous cold-admin search
#        rerun goose-anonymous goose-editor stop wait:<pid>
# Writes under /work/trovato/benchmarks/results/B5-73280b2c/<scale>/.
set -u
WORK=${WORK:-/work}
scale=$1 db=$2; shift 2
cd "$WORK/trovato" || exit 1
export DATABASE_URL=postgres://trovato:bench@127.0.0.1:5432/$db
export REDIS_URL=redis://127.0.0.1:6379
export TROVATO_ADMIN_PASSWORD=bench-password-1
out=benchmarks/results/B5-73280b2c/$scale
mkdir -p "$out"
log() { echo "$(date -u +%FT%TZ) $*" | tee -a "$out/run-log.txt"; }

# Empty Redis's non-session keys (keeps cache:gen, user_sessions:*, sessions).
redis_reset() {
  local n=0
  while read -r key; do
    case "$key" in cache:gen|user_sessions:*) continue ;; esac
    [[ "$key" =~ ^[A-Za-z0-9_-]{22}$ ]] && continue
    redis-cli -h 127.0.0.1 del "$key" >/dev/null; n=$((n+1))
  done < <(redis-cli -h 127.0.0.1 --scan)
  log "redis: deleted $n non-session keys"
}

start_server() {
  TROVATO_RATE_LIMIT_PAGE=100000000 TROVATO_RATE_LIMIT_STATIC=100000000 \
  TROVATO_RATE_LIMIT_SEARCH=100000000 TROVATO_RATE_LIMIT_LOGIN=100000000 \
  TROVATO_RATE_LIMIT_FORMS=100000000 TROVATO_RATE_LIMIT_API=100000000 \
  PORT=3000 setsid nohup /work/target/release/trovato serve >> "$out/serve.log" 2>&1 < /dev/null &
  echo $! > /work/serve.pid
  for i in $(seq 1 600); do curl -sf http://127.0.0.1:3000/health/live >/dev/null && break; sleep 1; done
  curl -sf http://127.0.0.1:3000/health/live >/dev/null || { log "server did not start"; exit 1; }
  log "server started pid $(cat /work/serve.pid) against $db"
  smoke
}

# Every page answers before anything is timed; the feed and the tag page must
# answer 200, or the run stops here.
smoke() {
  local p code
  for p in / /blog/feed.xml /blog/tag/topic-1 "/search?q=river"; do
    code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 120 "http://127.0.0.1:3000$p")
    log "smoke $p -> $code"
    case "$p" in /blog/feed.xml|/blog/tag/topic-1)
      [ "$code" = 200 ] || { log "smoke failed: $p answered $code; not measuring"; exit 1; } ;;
    esac
  done
}

# Alive and not a zombie (the container PID 1, sleep, never reaps).
alive() { [ -r "/proc/$1/stat" ] && ! awk "{exit \$3==\"Z\" ? 0 : 1}" "/proc/$1/stat"; }

stop_server() {
  local pid; pid=$(cat /work/serve.pid)
  kill "$pid"; while alive "$pid"; do sleep 1; done
  log "server stopped"
}

# Busy CPUs over the last <seconds> on the EPYC hypervisor and on kw1, from
# the cluster's Prometheus (read only); neighbor load is the difference.
neighbor() { # neighbor <seconds>
  local w=$1 h k
  pq() { curl -s -g http://10.43.163.8:9090/api/v1/query --data-urlencode "query=$1" |
    python3 -c 'import json,sys; r=json.load(sys.stdin)["data"]["result"]; print("%.1f" % float(r[0]["value"][1]) if r else "nan")'; }
  h=$(pq "sum(rate(node_cpu_seconds_total{mode!=\"idle\",mode!=\"steal\",instance=\"10.20.100.3:9100\"}[${w}s]))")
  k=$(pq "sum(rate(node_cpu_seconds_total{mode!=\"idle\",mode!=\"steal\",instance=\"kw1.pozza\"}[${w}s]))")
  echo "host_busy=$h kw1_busy=$k neighbor_load=$(python3 -c "print('%.1f' % ($h - $k))" 2>/dev/null)"
}

part() { # part <name> <command...>
  local name=$1; shift
  sleep 20
  log "BEGIN $name: $*"
  local t0; t0=$(date +%s)
  "$@" > "$out/$name.stdout.txt" 2>&1; local rc=$?
  sleep 15  # let Prometheus scrape the end of the part
  local w=$(( $(date +%s) - t0 )); [ "$w" -lt 60 ] && w=60
  log "END $name rc=$rc; over the part: $(neighbor "$w")"
}

goose() { # goose <scenario> <users> <run>
  local base="$out/goose-$1-$2-run$3"
  part "goose-$1-$2-run$3" /work/target/release/loadtest --host http://127.0.0.1:3000 \
    --scenarios "$1" --users "$2" --increase-rate "$2" --run-time 120s \
    --report-file "$base.md" --report-file "$base.json"
}

# Pages of a report with any run whose p99 is more than twice its median.
noisy_pages() { # noisy_pages <json>
  python3 -c '
import json,sys
d=json.load(open(sys.argv[1]))
print(" ".join(sorted(p for p,v in d["pages"].items() if any(r["p99_ms"]>2*r["median_ms"] for r in v["runs"]))))' "$1"
}

rerun() {
  local req pages
  for pair in "warm-anonymous:2000" "warm-admin:2000" "cold-anonymous:200" "cold-admin:200" "search:50"; do
    local name=${pair%%:*} base=${pair##*:}
    [ -f "$out/$name.json" ] || continue
    pages=$(noisy_pages "$out/$name.json")
    # A page over a second at its median misses its target many times over;
    # doubling its requests would take hours and tell nothing new.
    local slow; slow=$(python3 -c '
import json,sys
d=json.load(open(sys.argv[1]))
print(" ".join(sorted(p for p,v in d["pages"].items() if v["median_ms"]>1000)))' "$out/$name.json")
    for p in $slow; do
      case " $pages " in *" $p "*) log "rerun: $name $p skipped, median over 1 s"; pages=$(echo " $pages " | sed "s/ $p / /" | xargs) ;; esac
    done
    [ -z "$pages" ] && { log "rerun: $name steady, none needed"; continue; }
    req=$((base * 2))
    log "rerun: $name noisy pages: $pages; rerun with --requests $req"
    local extra=()
    case "$name" in *admin*) extra+=(--login gen_admin:bench-password-1) ;; esac
    case "$name" in cold*) extra+=(--cold) ;; esac
    local rruns=3; case "$name" in cold*) rruns=1 ;; esac
    part "$name-rerun-$req" scripts/bench.sh "${extra[@]}" --pages "$pages" --runs "$rruns" --requests "$req" \
      --label "$scale rerun requests $req" --out "$out/$name-rerun-$req.json"
  done
}

for step in "$@"; do
  case "$step" in
    wait:*) pid=${step#wait:}; while alive "$pid"; do sleep 5; done; log "waited for pid $pid" ;;
    start) redis_reset; start_server ;;
    smoke) smoke ;;
    warm-anonymous) part warm-anonymous scripts/bench.sh --pages "front item feed category" --runs 3 --requests 2000 --label "$scale" --out "$out/warm-anonymous.json" ;;
    warm-admin) part warm-admin scripts/bench.sh --pages admin --login gen_admin:bench-password-1 --runs 3 --requests 2000 --label "$scale" --out "$out/warm-admin.json" ;;
    cold-anonymous) part cold-anonymous scripts/bench.sh --cold --pages "item front category" --runs 3 --label "$scale" --out "$out/cold-anonymous.json" ;;
    cold-admin) part cold-admin scripts/bench.sh --cold --pages admin --login gen_admin:bench-password-1 --runs 3 --label "$scale" --out "$out/cold-admin.json" ;;
    search) part search scripts/bench.sh --pages search --runs 3 --requests 50 --label "$scale" --out "$out/search.json" ;;
    rerun) rerun ;;
    warm-diag) part warm-anonymous-diagnostic-fresh-server scripts/bench.sh --pages "front item feed category" --runs 3 --requests 2000 --label "$scale diagnostic, fresh server" --out "$out/warm-anonymous-diagnostic-fresh-server.json" ;;
    goose-anonymous) for users in 8 32 100; do for r in 1 2 3; do goose anonymous "$users" "$r"; done; done ;;
    goose-editor) for r in 1 2 3; do goose editor 8 "$r"; done ;;
    goose-editor-timeout300)
      for r in 1 2 3; do
        base="$out/goose-editor-8-timeout300-run$r"
        part "goose-editor-8-timeout300-run$r" /work/target/release/loadtest --host http://127.0.0.1:3000 \
          --scenarios editor --users 8 --increase-rate 8 --run-time 120s --timeout 300 \
          --report-file "$base.md" --report-file "$base.json"
      done ;;
    stop) stop_server ;;
    *) log "unknown step $step"; exit 2 ;;
  esac
done
log "DONE steps: $*"
