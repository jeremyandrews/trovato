#!/usr/bin/env bash
# Tests for deploy/hosted/build-catalogue.sh against a fixture plugin in a local
# git repository. A stand in for cargo writes the module, so nothing is
# downloaded or compiled. Run by scripts/ci-infra-check.sh.
#
#   deploy/hosted/test-build-catalogue.sh
set -euo pipefail

BUILD="$(cd "$(dirname "$0")" && pwd)/build-catalogue.sh"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
FAILS=0

pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }

# The cargo stand in: writes target/wasm32-wasip1/release/<package>.wasm.
cat >"$WORK/cargo" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
target_dir= package=
while [ $# -gt 0 ]; do
    case "$1" in
        --target-dir) target_dir=$2; shift ;;
        -p) package=$2; shift ;;
    esac
    shift
done
mkdir -p "$target_dir/wasm32-wasip1/release"
printf '\0asm' >"$target_dir/wasm32-wasip1/release/${package//-/_}.wasm"
SH
chmod +x "$WORK/cargo"

# fixture <name> <api_version>: a repository holding one plugin; prints its SHA.
fixture() {
    local repo="$WORK/repo-$1-$2"
    mkdir -p "$repo/plugins/$1/migrations"
    printf 'name = "%s"\napi_version = "%s"\n' "$1" "$2" >"$repo/plugins/$1/$1.info.toml"
    echo 'CREATE TABLE fixture (id int);' >"$repo/plugins/$1/migrations/0001_fixture.sql"
    git -C "$repo" init -q
    git -C "$repo" add .
    git -C "$repo" -c user.name=t -c user.email=t@example.invalid commit -qm fixture
    git -C "$repo" rev-parse HEAD
}

# build <name> <repo> <sha>: runs the script on a one entry catalogue into $WORK/out.
build() {
    rm -rf "$WORK/out"
    printf '[[plugin]]\nname = "%s"\ngit = "%s"\nrev = "%s"\npackage = "%s"\n' \
        "$1" "$2" "$3" "$1" >"$WORK/catalogue.toml"
    CATALOGUE="$WORK/catalogue.toml" CARGO="$WORK/cargo" TROVATO_API_VERSION=0.107 \
        "$BUILD" "$WORK/out" >"$WORK/log" 2>&1
}

# refused <test> <name> <repo> <sha>: the build fails with a refusal naming the plugin.
refused() {
    if build "$2" "$3" "$4"; then
        fail "$1 (built)"
    elif grep -q "^build-catalogue: $2: " "$WORK/log"; then
        pass "$1"
    else
        fail "$1 (did not name $2)"; sed 's/^/     /' "$WORK/log"
    fi
}

echo '# nothing yet' >"$WORK/empty.toml"
if CATALOGUE="$WORK/empty.toml" CARGO="$WORK/cargo" "$BUILD" "$WORK/out" >"$WORK/log" 2>&1; then
    fail "a catalogue with no plugin is refused"
else
    pass "a catalogue with no plugin is refused"
fi

sha=$(fixture short_sha 0.107)
refused "a short SHA is refused" short_sha "$WORK/repo-short_sha-0.107" "${sha:0:12}"

sha=$(fixture other_major 1.0)
refused "a plugin of another API major is refused" other_major "$WORK/repo-other_major-1.0" "$sha"

sha=$(fixture newer_minor 0.108)
refused "a plugin of a newer API minor is refused" newer_minor "$WORK/repo-newer_minor-0.108" "$sha"

sha=$(fixture good 0.106)
if build good "$WORK/repo-good-0.106" "$sha" &&
    [ -f "$WORK/out/good/good.info.toml" ] && [ -f "$WORK/out/good/good.wasm" ] &&
    [ -f "$WORK/out/good/migrations/0001_fixture.sql" ]; then
    pass "a valid plugin is assembled as <name>/<name>.info.toml, <name>.wasm and migrations/"
else
    fail "a valid plugin is assembled"; sed 's/^/     /' "$WORK/log"; find "$WORK/out" 2>/dev/null | sed 's/^/     /'
fi

if [ "$FAILS" -ne 0 ]; then
    echo "$FAILS failed"
    exit 1
fi
echo "build-catalogue tests passed"
