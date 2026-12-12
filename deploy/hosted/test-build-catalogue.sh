#!/usr/bin/env bash
# Tests for deploy/hosted/build-catalogue.sh against fixture plugins in local
# git repositories. A stand in for cargo writes the module, so nothing is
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

# The cargo stand in: writes target/wasm32-wasip1/release/<package>.wasm, or,
# with STUB_WASM set, a module of that name instead.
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
printf '\0asm' >"$target_dir/wasm32-wasip1/release/${STUB_WASM:-${package//-/_}}.wasm"
SH
chmod +x "$WORK/cargo"

# fixture <name> <api_version line> [<default_enabled>]: a repository holding
# one plugin, committed twice (versions "1" then "2"); prints the first SHA.
fixture() {
    local repo="$WORK/repo-$1" first
    mkdir -p "$repo/plugins/$1/migrations"
    echo 'CREATE TABLE fixture (id int);' >"$repo/plugins/$1/migrations/0001_fixture.sql"
    git -C "$repo" init -q
    for version in 1 2; do
        printf 'name = "%s"\nversion = "%s"\n%s\ndefault_enabled = %s\n\n[taps]\nweight = 0\n' \
            "$1" "$version" "$2" "${3:-false}" >"$repo/plugins/$1/$1.info.toml"
        git -C "$repo" add .
        git -C "$repo" -c user.name=t -c user.email=t@example.invalid commit -qm "v$version"
        [ "$version" = 2 ] || first=$(git -C "$repo" rev-parse HEAD)
    done
    echo "$first"
}

# entry <name> <sha> [indent]: one catalogue table for a fixture.
entry() {
    printf '[[plugin]]\n%sname = "%s"\n%sgit = "%s"\n%srev = "%s"\n%spackage = "%s"\n\n' \
        "${3:-}" "$1" "${3:-}" "$WORK/repo-$1" "${3:-}" "$2" "${3:-}" "$1"
}

# build: runs the script on $WORK/catalogue.toml into $WORK/out.
build() {
    CATALOGUE="$WORK/catalogue.toml" CARGO="$WORK/cargo" TROVATO_API_VERSION=0.107 \
        "$BUILD" "$WORK/out" >"$WORK/log" 2>&1
}

# refused <test> <name>: the build fails with a refusal naming the plugin.
refused() {
    rm -rf "$WORK/out"
    if build; then
        fail "$1 (built)"
    elif grep -q "^build-catalogue: $2: " "$WORK/log"; then
        pass "$1"
    else
        fail "$1 (did not name $2)"; sed 's/^/     /' "$WORK/log"
    fi
}

echo '# nothing yet' >"$WORK/catalogue.toml"
if ! build && grep -q 'lists no \[\[plugin\]\]' "$WORK/log"; then
    pass "a catalogue with no plugin is refused"
else
    fail "a catalogue with no plugin is refused"; sed 's/^/     /' "$WORK/log"
fi

sha=$(fixture short_sha 'api_version = "0.107"')
entry short_sha "${sha:0:12}" >"$WORK/catalogue.toml"
refused "a short SHA is refused" short_sha

printf '[[plugin]]\nname = "no_package"\ngit = "x"\nrev = "%s"\n' "$sha" >"$WORK/catalogue.toml"
refused "an entry without a package is refused" no_package

sha=$(fixture other_major 'api_version = "1.0"')
entry other_major "$sha" >"$WORK/catalogue.toml"
refused "a plugin of another API major is refused" other_major

sha=$(fixture newer_minor 'api_version = "0.108"')
entry newer_minor "$sha" >"$WORK/catalogue.toml"
refused "a plugin of a newer API minor is refused" newer_minor

sha=$(fixture on_by_default 'api_version = "0.107"' true)
entry on_by_default "$sha" >"$WORK/catalogue.toml"
refused "a plugin enabled by default is refused" on_by_default

good=$(fixture good 'api_version = "0.106"')
second=$(fixture second 'api_version = "0.107" # a comment')
{ entry good "$good"; entry second "$second" '  '; } >"$WORK/catalogue.toml"
rm -rf "$WORK/out"
if build && [ -f "$WORK/out/good/good.info.toml" ] && [ -f "$WORK/out/good/good.wasm" ] &&
    [ -f "$WORK/out/good/migrations/0001_fixture.sql" ]; then
    pass "a valid plugin is assembled as <name>/<name>.info.toml, <name>.wasm and migrations/"
else
    fail "a valid plugin is assembled"; sed 's/^/     /' "$WORK/log"; find "$WORK/out" 2>/dev/null | sed 's/^/     /'
fi
if grep -q '^version = "1"$' "$WORK/out/good/good.info.toml" 2>/dev/null; then
    pass "the pinned commit is built, not the repository's newest"
else
    fail "the pinned commit is built, not the repository's newest"
fi
if [ -f "$WORK/out/second/second.wasm" ]; then
    pass "every entry is built, indented keys and comments included"
else
    fail "every entry is built, indented keys and comments included"; sed 's/^/     /' "$WORK/log"
fi

entry good "$good" >"$WORK/catalogue.toml"
if ! STUB_WASM=renamed build && [ -f "$WORK/out/good/good.wasm" ] && [ -f "$WORK/out/good/good.info.toml" ]; then
    pass "a failed rebuild leaves the previous plugin in place"
else
    fail "a failed rebuild leaves the previous plugin in place"; find "$WORK/out" 2>/dev/null | sed 's/^/     /'
fi

if [ "$FAILS" -ne 0 ]; then
    echo "$FAILS failed"
    exit 1
fi
echo "build-catalogue tests passed"
