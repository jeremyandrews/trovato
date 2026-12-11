#!/bin/bash
# Tests for the measurement scripts, with stub psql, cargo, curl, kubectl and
# trovato on PATH. Run from anywhere: bash test_scripts.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
mkdir -p "$t/bin" "$t/work/trovato" "$t/work/target/release"
export PATH="$t/bin:$PATH" WORK="$t/work"
fails=0
check() { # check <name> <expected exit> <actual exit>
  if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: exit $3, expected $2"; fails=$((fails+1)); fi
}
stub() { printf '#!/bin/bash\n%s\n' "$2" > "$t/bin/$1"; chmod +x "$t/bin/$1"; }

# perftest.sh exits with cargo test's status.
stub psql 'exit 0'
stub cargo 'exit 101'
"$here/perftest.sh" >/dev/null 2>&1; check "perftest: failing cargo test fails the wrapper" 101 $?
stub cargo 'exit 0'
"$here/perftest.sh" >/dev/null 2>&1; check "perftest: passing cargo test passes" 0 $?

# gen.sh: only the B5 databases; a failed create stops before generating;
# a failed generation is the script's status.
printf '#!/bin/bash\necho ran >> %s/generated\nexit ${GEN_RC:-0}\n' "$t" > "$t/work/target/release/trovato"
chmod +x "$t/work/target/release/trovato"
"$here/gen.sh" 'x; DROP DATABASE y' 10 >/dev/null 2>&1; check "gen: rejects a name outside the three" 2 $?
stub psql 'case "$*" in *"CREATE DATABASE"*) exit 1 ;; esac; exit 0'
"$here/gen.sh" trovato_10k 10 >/dev/null 2>&1; check "gen: failed create stops" 1 $?
[ -e "$t/generated" ] && { echo "FAIL gen: generator ran after a failed create"; fails=$((fails+1)); } || echo "ok   gen: generator not run after a failed create"
stub psql 'exit 0'
GEN_RC=3 "$here/gen.sh" trovato_10k 10 >/dev/null 2>&1; check "gen: failed generation fails the script" 3 $?
"$here/gen.sh" trovato_10k 10 >/dev/null 2>&1; check "gen: success" 0 $?

# measure.sh smoke: the feed or the tag page answering anything but 200 stops it.
stub curl 'for a; do u=$a; done; case "$u" in *feed.xml) echo -n "${FEED:-200}" ;; *) echo -n 200 ;; esac'
FEED=500 "$here/measure.sh" t trovato_t smoke >/dev/null 2>&1; check "measure: feed 500 stops before timing" 1 $?
"$here/measure.sh" t trovato_t smoke >/dev/null 2>&1; check "measure: all 200 passes" 0 $?

# quiet.sh: pods come from structured data; restarted pods, Minecraft on kw1,
# missing CPU samples and failed queries are never read as quiet.
cat > "$t/bin/kubectl" <<'K'
#!/bin/bash
case "$*" in
  *"get node"*) echo '[{"effect":"NoSchedule","key":"pozza/amd64","value":"true"}]' ;;
  *"get pods"*) [ -n "${PODS_FAIL:-}" ] && exit 1; printf '%b' "$PODS" ;;
  *"top pod"*) printf '%b' "$TOP" ;;
esac
K
chmod +x "$t/bin/kubectl"
cp "$here/quiet.sh" "$here/k" "$t/"
printf '#!/bin/bash\necho "host_busy=4.0 kw1_busy=1.0 neighbor_load=${NL:-3.0} plex=0.0"\n' > "$t/neighbor.sh"; chmod +x "$t/neighbor.sh"
ds='monitoring\talloy-x\tkw1.pozza\tDaemonSet\t\n'
export PODS="${ds}web\tapp-1\tkw1.pozza\tReplicaSet\t\n" TOP="monitoring alloy-x 10m 1Mi\nweb app-1 900m 1Mi\n"
"$t/quiet.sh" >/dev/null; check "quiet: a busy pod on kw1 (any restart count) is not quiet" 1 $?
export PODS="${ds}minecraft\tmc-0\tkw1.pozza\tStatefulSet\t\n" TOP="monitoring alloy-x 10m 1Mi\nminecraft mc-0 5m 1Mi\n"
"$t/quiet.sh" >/dev/null; check "quiet: an idle Minecraft pod on kw1 is not quiet" 1 $?
export PODS="${ds}web\tapp-1\tkw1.pozza\t\t\n" TOP="monitoring alloy-x 10m 1Mi\n"
"$t/quiet.sh" >/dev/null; check "quiet: a kw1 pod with no CPU sample is an error" 2 $?
export PODS="${ds}goose-x\tload-1\tkw3.pozza\tJob\tload\n" TOP="monitoring alloy-x 10m 1Mi\n"
"$t/quiet.sh" >/dev/null; check "quiet: a load test on another node is not quiet" 1 $?
PODS_FAIL=1 "$t/quiet.sh" >/dev/null; check "quiet: a failed pod listing is an error" 2 $?
export PODS="$ds" TOP="monitoring alloy-x 10m 1Mi\n"
"$t/quiet.sh" >/dev/null; check "quiet: only DaemonSets is quiet" 0 $?

python3 "$here/test_tables.py" >/dev/null 2>&1; check "tables: python tests" 0 $?

[ "$fails" = 0 ] && echo "all passed" || { echo "$fails failed"; exit 1; }
