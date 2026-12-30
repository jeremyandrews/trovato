#!/usr/bin/env bash
# shellcheck disable=SC2015,SC2016 # `A && ok || bad`: ok never fails; single quotes hold jq programs
# Test work-pod.sh against a fake kubectl that keeps the pods it is given as
# files, and runs an `exec` here, in a directory holding a stand in for the
# image's ./trovato. The Deployment it hands out is the committed `network`
# one. No cluster. Run by scripts/ci-infra-check.sh.
#
#   deploy/aws/scripts/test-work-pod.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILS=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAILS=$((FAILS + 1)); [[ ! -f "$WORK/log" ]] || sed 's/^/     /' "$WORK/log"; }

mkdir -p "$WORK/bin" "$WORK/image" "$WORK/state/pods"
export STATE="$WORK/state" FAKE_ROOT="$WORK/image" TMPDIR="$WORK"
: >"$STATE/deleted"
: >"$STATE/kubectl.log"
: >"$STATE/created.json"

# The committed manifests as the API server returns them (JSON), read with a
# converter for the block style they are written in: Perl and its core JSON::PP
# are on every runner (lib.sh derives the SMTP password with Perl too).
yaml_json() { # yaml_json <file>: each document of a block style manifest as one line of JSON
    perl -MJSON::PP -e '
        my @lines;
        for (split /\n/, do { local $/; open my $f, "<", $ARGV[0] or die "$ARGV[0]: $!"; <$f> }) {
            next if /^\s*(#.*)?$/;
            if (/^---\s*$/) { push @lines, [-1, "---"]; next }
            /^( *)(.*?)\s*$/; push @lines, [length $1, $2];
        }
        my $i = 0;
        # A comment ends a value where " #" starts outside quotes, as in YAML.
        sub scalar_of {
            my $v = shift;
            return JSON::PP::decode_json("[$1]")->[0] if $v =~ /^("(?:[^"\\]|\\.)*")(?:\s+#.*)?$/;
            return $1 if $v =~ /^\x27([^\x27]*)\x27(?:\s+#.*)?$/;
            die "unsupported: $v\n" if $v =~ /^["\x27]/;
            $v =~ s/\s+#[^"\x27]*$//;
            return [map { scalar_of($_) } ($1 =~ /("(?:[^"\\]|\\.)*"|[^,\s][^,]*)/g)] if $v =~ /^\[(.*)\]$/;
            return {} if $v eq "{}";
            return $v + 0 if $v =~ /^-?\d+$/;
            return JSON::PP::true if $v eq "true";
            return JSON::PP::false if $v eq "false";
            return undef if $v eq "null";
            die "unsupported: $v\n" if $v =~ /^[|>&*!]/;
            return $v;
        }
        sub node {
            my $ind = shift;
            if ($lines[$i][1] =~ /^- ?/) {
                my @seq;
                while ($i < @lines && $lines[$i][0] == $ind && $lines[$i][1] =~ /^-(?: (.*))?$/) {
                    my $rest = $1 // "";
                    if ($rest eq "") { $i++; push @seq, node($lines[$i][0]) }
                    elsif ($rest =~ /^[\w.\/-]+:( |$)/) { $lines[$i] = [$ind + 2, $rest]; push @seq, node($ind + 2) }
                    else { push @seq, scalar_of($rest); $i++ }
                }
                return \@seq;
            }
            my %map;
            while ($i < @lines && $lines[$i][0] == $ind && $lines[$i][1] !~ /^-( |$)/) {
                $lines[$i][1] =~ /^("[^"]*"|[^:]+):(?: (.*))?$/ or die "not a mapping: $lines[$i][1]\n";
                my ($k, $v) = ($1, $2 // "");
                $v = "" if $v =~ /^#/;
                $k =~ s/^"(.*)"$/$1/;
                $i++;
                if ($v ne "") { $map{$k} = scalar_of($v) }
                elsif ($i < @lines && ($lines[$i][0] > $ind || ($lines[$i][0] == $ind && $lines[$i][1] =~ /^-( |$)/))) { $map{$k} = node($lines[$i][0]) }
                else { $map{$k} = undef }
            }
            return \%map;
        }
        my $json = JSON::PP->new->canonical;
        while ($i < @lines) {
            if ($lines[$i][1] eq "---") { $i++; next }
            print $json->encode(node($lines[$i][0])), "\n";
        }
    ' "$1"
}
# The converter itself, on the syntax the manifests use, comments included:
# what a YAML reader makes of it, written out by hand.
cat >"$WORK/sample.yaml" <<'YAML'
# a comment line
kind: Pod # an inline comment
metadata:
  name: "a #b" # not part of the name
  labels: # a comment where a mapping starts
    app.kubernetes.io/name: trovato
spec:
  replicas: 2
  flag: true
  args: ["sleep", "60"]
  empty: {}
  list:
    - name: one # its comment
      value: 'q #r'
    - plain
---
kind: Second
YAML
expected='{"kind":"Pod","metadata":{"labels":{"app.kubernetes.io/name":"trovato"},"name":"a #b"},"spec":{"args":["sleep","60"],"empty":{},"flag":true,"list":[{"name":"one","value":"q #r"},"plain"],"replicas":2}}
{"kind":"Second"}'
[[ "$(yaml_json "$WORK/sample.yaml")" == "$expected" ]] || { echo "FAIL the manifest converter: $(yaml_json "$WORK/sample.yaml" 2>&1)"; exit 1; }
yaml_json "$HERE/../sites/network/50-deployment.yaml" >"$STATE/deployment.json"
[[ "$(jq -r .kind "$STATE/deployment.json")" == Deployment ]] || { echo "FAIL the committed Deployment did not read"; exit 1; }
# A server pod of that Deployment, for `stop` to refuse.
jq '{apiVersion: "v1", kind: "Pod", metadata: {name: "trovato-7d9c6b5f4-x2x9q", labels: .spec.template.metadata.labels}, spec: .spec.template.spec}' \
    "$STATE/deployment.json" >"$STATE/pods/trovato-7d9c6b5f4-x2x9q.json"

cat >"$WORK/bin/kubectl" <<'SH'
#!/usr/bin/env bash
echo "kubectl $*" >>"$STATE/kubectl.log"
[[ "$1" == --context ]] && shift 2
[[ "$1" == -n ]] && shift 2
notfound() { echo "Error from server (NotFound): pods \"$1\" not found" >&2; exit 1; }
case "$1 $2" in
"get deployment") cat "$STATE/deployment.json" ;;
"create -f")
    cat >"$STATE/created.json"
    name="$(jq -r .metadata.name "$STATE/created.json")"
    if [[ -n "${FAKE_NAME_TAKEN:-}" ]]; then
        # Another run's pod has the name already.
        jq '.metadata.labels["other-run"] = "yes"' "$STATE/created.json" >"$STATE/pods/$name.json"
        echo "Error from server (AlreadyExists): pods \"$name\" already exists" >&2
        exit 1
    fi
    cp "$STATE/created.json" "$STATE/pods/$name.json" ;;
wait\ *)
    [[ -z "${FAKE_NOT_READY:-}" ]] || { echo "error: timed out waiting for the condition" >&2; exit 1; }
    [[ -f "$STATE/pods/${3#pod/}.json" ]] || notfound "${3#pod/}" ;;
"get pod")
    [[ -f "$STATE/pods/$3.json" ]] || notfound "$3"
    [[ -z "${FAKE_WARN:-}" ]] || echo "Warning: v1 ComponentStatus is deprecated" >&2
    if [[ "$*" == *"-o json"* ]]; then cat "$STATE/pods/$3.json"; else echo "$3 0/1 Pending"; fi ;;
"delete pod") rm -f "$STATE/pods/$3.json"; echo "$3" >>"$STATE/deleted" ;;
exec\ *)
    pod="$3"
    [[ -f "$STATE/pods/${pod#pod/}.json" ]] || notfound "${pod#pod/}"
    while [[ "$1" != -- ]]; do shift; done
    shift
    cd "$FAKE_ROOT"
    exec "$@" ;;
*) echo "fake kubectl: unexpected $*" >&2; exit 1 ;;
esac
SH
# The image's ./trovato: echoes its arguments and what reached its standard
# input, exits with the status asked for, and can wait to be interrupted.
cat >"$WORK/image/trovato" <<'SH'
#!/usr/bin/env bash
echo "args: $*"
case "$1" in
stdin) echo "stdin: $(cat)" ;;
fail) exit "$2" ;;
slow) : >"$STATE/slow-started"; sleep 30 ;;
esac
SH
chmod +x "$WORK/bin/kubectl" "$WORK/image/trovato"
export PATH="$WORK/bin:$PATH"

wp() { bash "$HERE/work-pod.sh" "$@" >"$WORK/log" 2>&1; }
work_pods() { find "$STATE/pods" -name 'trovato-work-*.json' | wc -l | tr -d ' '; }

# 1. run: standard input reaches the command, the output is shown, the status
# is 0, and the pod is gone after.
if printf 'secret-typed-here\n' | wp network run stdin --site trovato-rs &&
    grep -qx 'args: stdin --site trovato-rs' "$WORK/log" && grep -qx 'stdin: secret-typed-here' "$WORK/log"; then
    ok "standard input reaches the command, and its output is shown"
else bad "standard input and output"; fi
[[ "$(work_pods)" == 0 && "$(wc -l <"$STATE/deleted" | tr -d ' ')" == 1 ]] && ok "the pod is removed after a success" || bad "the pod stayed after a success"
grep -q 'secret-typed-here' "$STATE/kubectl.log" "$STATE/created.json" && bad "what came on standard input reached a command line or the pod" ||
    ok "what came on standard input is on no command line and in no manifest"

# 2. The command's status comes back, and the pod goes after a failure too.
: >"$STATE/deleted"
status=0
wp network run fail 7 || status=$?
[[ "$status" == 7 ]] && ok "the command's exit status comes back (7)" || bad "the exit status: $status, not 7"
[[ "$(work_pods)" == 0 && -s "$STATE/deleted" ]] && ok "the pod is removed after a failure" || bad "the pod stayed after a failure"

# 3. A pod that never becomes ready: an error, and it is removed.
: >"$STATE/deleted"
if FAKE_NOT_READY=1 wp network run version; then bad "a pod that never started must fail"; else
    grep -q 'did not start' "$WORK/log" && [[ "$(work_pods)" == 0 && -s "$STATE/deleted" ]] &&
        ok "a pod that never becomes ready fails the run and is removed" || bad "a pod that never started"
fi

# 4. An interrupt (Ctrl-C reaches the whole foreground process group) while
# the command runs: the run stops with 130 and the pod is removed.
: >"$STATE/deleted"
rm -f "$STATE/slow-started"
set -m
bash "$HERE/work-pod.sh" network run slow >"$WORK/log" 2>&1 &
pid=$!
set +m
for _ in $(seq 100); do [[ -e "$STATE/slow-started" ]] && break; sleep 0.1; done
if [[ -e "$STATE/slow-started" ]]; then
    kill -INT -- "-$pid"
    status=0
    wait "$pid" || status=$?
    [[ "$status" == 130 ]] && ok "an interrupt stops the run with status 130" || bad "an interrupt: status $status"
    [[ "$(work_pods)" == 0 && -s "$STATE/deleted" ]] && ok "the pod is removed after an interrupt" || bad "the pod stayed after an interrupt"
else
    kill -- "-$pid" 2>/dev/null || true
    bad "the slow command never started"
fi

# 5. The pod itself: the Deployment's pod, but no server.
: >"$STATE/kubectl.log"
wp network run version || bad "a run of the pod to look at"
pod="$STATE/created.json"
# For scripts/ci-infra-check.sh, which runs the manifest checks on it.
[[ -z "${WORK_POD_MANIFEST:-}" ]] || cp "$pod" "$WORK_POD_MANIFEST"
dep="$STATE/deployment.json"
check() { # check <label> <jq test, with $dep the Deployment>
    if jq -e --slurpfile dep "$dep" "$2" "$pod" >/dev/null; then ok "$1"; else bad "$1"; fi
}
check "a Pod in the site's namespace, named as work pods are" '.kind == "Pod" and .metadata.namespace == "network" and (.metadata.name | test("^trovato-work-[0-9]{14}-[0-9a-f]{8}$"))'
check "labelled trovato, component work" '.metadata.labels == {"app.kubernetes.io/name": "trovato", "app.kubernetes.io/component": "work"}'
check "the servers' image" '.spec.containers[0].image == $dep[0].spec.template.spec.containers[0].image'
check "their settings and Secret" '.spec.containers[0].envFrom == $dep[0].spec.template.spec.containers[0].envFrom'
check "their volumes and mounts" '.spec.volumes == $dep[0].spec.template.spec.volumes and .spec.containers[0].volumeMounts == $dep[0].spec.template.spec.containers[0].volumeMounts'
check "their service account, and no other" '.spec.serviceAccountName == $dep[0].spec.template.spec.serviceAccountName and .spec.serviceAccountName == "trovato"'
check "their security settings" '.spec.securityContext == $dep[0].spec.template.spec.securityContext and .spec.containers[0].securityContext == $dep[0].spec.template.spec.containers[0].securityContext'
check "one container, with no probe, port or hook" '(.spec.containers | length) == 1 and (.spec.containers[0] | has("livenessProbe") or has("readinessProbe") or has("startupProbe") or has("ports") or has("lifecycle") | not)'
check "memory of its own" '.spec.containers[0].resources == {requests: {cpu: "250m", memory: "512Mi"}, limits: {memory: "1Gi"}}'
check "a deadline after which Kubernetes ends it, which its command matches" '.spec.activeDeadlineSeconds == 14400 and .spec.containers[0].command == ["sleep", "14400"] and .spec.restartPolicy == "Never"'
check "not moved half way" '.metadata.annotations["karpenter.sh/do-not-disrupt"] == "true"'
check "no zone spread of its own" '.spec | has("topologySpreadConstraints") | not'
# Nothing that counts the servers counts it: the Service, the autoscaler (by
# the Deployment's selector), the disruption budget and the zone spread all
# select by labels the pod does not have.
selects() { # selects <selector JSON>: whether it selects the work pod
    jq -e --argjson s "$1" '.metadata.labels as $l | $s | to_entries | all(.value == $l[.key])' "$pod" >/dev/null
}
sites="$HERE/../sites/network"
service="$(yaml_json "$sites/60-service.yaml" | jq -c .spec.selector)"
budget="$(yaml_json "$sites/80-scaling.yaml" | jq -c 'select(.kind == "PodDisruptionBudget") | .spec.selector.matchLabels')"
[[ "$(yaml_json "$sites/80-scaling.yaml" | jq -r 'select(.kind == "HorizontalPodAutoscaler") | .spec.scaleTargetRef.name')" == trovato ]] || bad "the autoscaler scales another Deployment"
scaler="$(jq -c .spec.selector.matchLabels "$dep")"
for s in "the Service:$service" "the autoscaler (the Deployment's selector):$scaler" "the disruption budget:$budget"; do
    selects "${s#*:}" && bad "${s%%:*} selects the work pod" || ok "${s%%:*} does not select it"
done
while read -r spread; do
    selects "$spread" && bad "a zone spread rule counts the work pod" || ok "the servers' zone spread does not count it"
done < <(jq -c '.spec.template.spec.topologySpreadConstraints[].labelSelector.matchLabels' "$dep")
selects '{"app.kubernetes.io/name":"trovato"}' && ok "(and the check does see a selector that matches the pod)" || bad "the selector check sees nothing"
# The network policies select every pod of the site ({}): the same ways in and out as the servers.
[[ "$(yaml_json "$HERE/../sites/network/90-network-policy.yaml" | jq -c .spec.podSelector | sort -u)" == "{}" ]] &&
    ok "the network policies hold it as they hold the servers" || bad "a network policy does not select every pod"
grep -E ' exec ' "$STATE/kubectl.log" | grep -qv 'exec -i pod/trovato-work-' && bad "an exec went to a pod that is not a work pod" || ok "the command ran in the work pod"

# 6. start and stop: start prints the prefix, which runs a program in the
# pod, and stop removes it.
: >"$STATE/deleted"
if prefix="$(bash "$HERE/work-pod.sh" network start 2>"$WORK/log")" &&
    [[ "$prefix" =~ ^kubectl\ --context\ trovato\ -n\ network\ exec\ -i\ pod/(trovato-work-[0-9]{14}-[0-9a-f]{8})\ --$ ]]; then
    name="${BASH_REMATCH[1]}"
    ok "start prints the prefix of a waiting pod"
    read -r -a run <<<"$prefix"
    [[ "$("${run[@]}" ./trovato version)" == "args: version" ]] && ok "and the prefix runs a program in it" || bad "the prefix runs nothing"
    [[ -f "$STATE/pods/$name.json" && ! -s "$STATE/deleted" ]] && ok "the pod stays until it is stopped" || bad "start did not leave the pod"
    wp network stop "$name" && [[ ! -f "$STATE/pods/$name.json" ]] && ok "stop removes it" || bad "stop did not remove it"
    wp network stop "$name" && ok "stopping it again is no error" || bad "a second stop"
else bad "start: '${prefix:-}'"; fi
: >"$STATE/deleted"
if FAKE_NOT_READY=1 wp network start; then bad "a start that never became ready must fail"; else
    [[ "$(work_pods)" == 0 && -s "$STATE/deleted" ]] && ok "a start that fails leaves no pod" || bad "a failed start left a pod"
fi

# 7. stop refuses a server, by its name and by its labels.
if wp network stop trovato-7d9c6b5f4-x2x9q; then bad "stop removed a server"; else
    [[ -f "$STATE/pods/trovato-7d9c6b5f4-x2x9q.json" ]] && grep -q 'not a work pod' "$WORK/log" && ok "stop refuses a server" || bad "stop and a server"
fi
jq '.metadata.name = "trovato-work-20261230120000-abcdef01"' "$STATE/pods/trovato-7d9c6b5f4-x2x9q.json" >"$STATE/pods/trovato-work-20261230120000-abcdef01.json"
if wp network stop trovato-work-20261230120000-abcdef01; then bad "stop removed a server named like a work pod"; else
    [[ -f "$STATE/pods/trovato-work-20261230120000-abcdef01.json" ]] && grep -q 'is not a work pod' "$WORK/log" &&
        ok "stop refuses a server even under a work pod's name" || bad "stop and a disguised server"
fi
rm -f "$STATE/pods/trovato-work-20261230120000-abcdef01.json"

# 7b. A create the cluster refuses because the name is taken (another run's
# pod): that pod is left alone, by run and by start.
for mode in run start; do
    : >"$STATE/deleted"
    rm -f "$STATE"/pods/trovato-work-*.json
    if [[ "$mode" == run ]]; then FAKE_NAME_TAKEN=1 wp network run version && status=0 || status=$?
    else FAKE_NAME_TAKEN=1 wp network start && status=0 || status=$?; fi
    [[ "$status" != 0 && ! -s "$STATE/deleted" && "$(work_pods)" == 1 ]] &&
        ok "$mode: a name another run's pod has fails, and that pod is not removed" || bad "$mode and a name already taken"
done
rm -f "$STATE"/pods/trovato-work-*.json

# 7c. stop of a work pod while kubectl warns on its standard error: removed.
: >"$STATE/deleted"
if name="$(bash "$HERE/work-pod.sh" network start 2>/dev/null | grep -oE 'trovato-work-[0-9]{14}-[0-9a-f]{8}')" &&
    FAKE_WARN=1 wp network stop "$name" && [[ ! -f "$STATE/pods/$name.json" ]] && grep -q 'Warning' "$WORK/log"; then
    ok "stop removes a work pod when kubectl also prints a warning, and shows it"
else bad "stop with a warning"; fi

# 7d. A password as an argument is refused before kubectl runs; the same
# command with the password on standard input runs.
for args in "user reset-password alice hunter2hunter2 --site trovato-rs" "user reset-password --site trovato-rs alice hunter2hunter2" \
    "generate --admin-password hunter2hunter2" "generate --admin-password=hunter2hunter2"; do
    : >"$STATE/kubectl.log"
    # shellcheck disable=SC2086 # the words of the command, split on purpose
    if wp network run $args; then bad "a password as an argument ran: $args"; else
        [[ ! -s "$STATE/kubectl.log" ]] && grep -q 'never an argument' "$WORK/log" &&
            ok "refused before kubectl: ${args%%hunter2*}..." || bad "the refusal of: $args"
    fi
done
printf 'hunter2hunter2\n' | wp network run user reset-password alice --site trovato-rs &&
    grep -qx 'args: user reset-password alice --site trovato-rs' "$WORK/log" &&
    ok "user reset-password with the password on standard input runs" || bad "user reset-password on standard input"
wp network run site item list trovato-rs alice && ok "a command that is not reset-password keeps its arguments" || bad "another command with two arguments"

# 8. Usage: no command, a bad site, a bad deadline.
wp network run && bad "run with no command" || ok "run with no command is refused"
wp Network run version && bad "a bad site name" || ok "a bad site name is refused"
WORK_POD_SECONDS=10 wp network run version && bad "a deadline under a minute" || ok "a deadline under a minute is refused"
ls -d "$WORK"/trovato.* >/dev/null 2>&1 && bad "a private directory was left behind" || ok "no private directory is left behind"

echo
if [[ "$FAILS" -ne 0 ]]; then echo "$FAILS check(s) failed"; exit 1; fi
echo "work-pod.sh: all checks passed"
