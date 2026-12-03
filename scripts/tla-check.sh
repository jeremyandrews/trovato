#!/usr/bin/env bash
#
# Model check the TLA+ specs under verification/tla/ with TLC (B405).
#
#   ./scripts/tla-check.sh
#
# Each spec has one configuration per design. A configuration named
# <Spec>.cfg is the design the code implements and must pass. A configuration
# named <Spec>_<variant>.cfg is an earlier or weaker design and must FAIL with
# the invariant named in its `\* expect:` line: if it ever passes, the spec no
# longer sees the bug it was written to catch, and a green run of the real
# configuration would prove nothing.
#
# tla2tools.jar is pinned by version and SHA-256 and downloaded to
# $TLA_JAR_DIR (default: $TMPDIR, or /tmp). A file there with the wrong
# checksum is refused, not used. JAVA names the Java to run (default: java).
set -euo pipefail

TLA_VERSION="v1.7.4"
TLA_SHA256="936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"
TLA_URL="https://github.com/tlaplus/tlaplus/releases/download/${TLA_VERSION}/tla2tools.jar"

root="$(cd "$(dirname "$0")/.." && pwd)"
specs="$root/verification/tla"
jar_dir="${TLA_JAR_DIR:-${TMPDIR:-/tmp}}"
jar="$jar_dir/tla2tools-${TLA_VERSION}.jar"
java="${JAVA:-java}"

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

mkdir -p "$jar_dir"
if [ ! -f "$jar" ]; then
    curl -fsSL --retry 3 -o "$jar.part" "$TLA_URL"
    mv "$jar.part" "$jar"
fi
got="$(sha256 "$jar")"
if [ "$got" != "$TLA_SHA256" ]; then
    echo "::error::$jar has SHA-256 $got, expected $TLA_SHA256" >&2
    exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cp "$specs"/*.tla "$specs"/*.cfg "$work"/

status=0
for cfg in "$work"/*.cfg; do
    name="$(basename "$cfg" .cfg)"
    spec="${name%%_*}"
    log="$work/$name.log"
    echo "::group::TLC $spec with $name.cfg"
    set +e
    (cd "$work" && "$java" -XX:+UseParallelGC -cp "$jar" tlc2.TLC \
        -workers auto -deadlock -cleanup -difftrace \
        -metadir "$work/states-$name" \
        -config "$name.cfg" "$spec.tla") >"$log" 2>&1
    code=$?
    set -e
    grep -vE '^Progress\(' "$log"
    echo "::endgroup::"
    summary="$(grep -E 'states generated' "$log" | tail -1)"
    if [ "$name" = "$spec" ]; then
        if [ "$code" -eq 0 ] && grep -q 'No error has been found' "$log"; then
            echo "$name: no violation. $summary"
        else
            echo "::error::$name.cfg must pass and did not (TLC exit $code)"
            status=1
        fi
    else
        expect="$(sed -nE 's/^\\\* expect: ([A-Za-z]+) violated.*/\1/p' "$cfg")"
        if [ -z "$expect" ]; then
            echo "::error::$name.cfg has no '\\* expect: <Invariant> violated' line"
            status=1
        elif grep -q "Invariant $expect is violated" "$log"; then
            echo "$name: $expect violated, as expected. $summary"
        else
            echo "::error::$name.cfg must violate $expect and did not (TLC exit $code)"
            status=1
        fi
    fi
done
exit "$status"
