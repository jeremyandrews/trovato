#!/usr/bin/env bash
# Build every plugin in deploy/hosted/catalogue.toml, the plugins a hosted
# network runs that live in other repositories, into <out_dir>/<name>/ with
# <name>.info.toml, <name>.wasm and migrations/: the shape the kernel image
# gives its own plugins. Point PLUGINS_DIR at the image's plugins and then at
# <out_dir>.
#
# Each entry is fetched at its full commit SHA alone into a temporary directory
# and built there, so that repository's rust-toolchain.toml picks the compiler
# and nothing touches this workspace. An entry is refused, by name, when its SHA
# is not 40 hex characters, its api_version would not load on this kernel (the
# same rule as the kernel's: same major, minor no newer), or its manifest does
# not say `default_enabled = false`: serve installs a newly found plugin that
# is enabled by default before any policy is set, so it would run on every
# blog. A plugin's directory in <out_dir> is replaced only once its
# replacement is complete.
#
#   deploy/hosted/build-catalogue.sh <out_dir>
#
# CATALOGUE names another catalogue file; TROVATO_API_VERSION the kernel API
# (major.minor) to check against, when the install runs another kernel than
# this checkout's version; CARGO another cargo.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
CATALOGUE="${CATALOGUE:-$HERE/catalogue.toml}"
CARGO="${CARGO:-cargo}"
OUT="${1:?usage: build-catalogue.sh <out_dir>}"

die() {
    echo "build-catalogue: $*" >&2
    exit 1
}

if [ -z "${TROVATO_API_VERSION:-}" ]; then
    TROVATO_API_VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\([0-9]*\.[0-9]*\)\..*"/\1/p' "$HERE/../../Cargo.toml")
fi
kernel_major=${TROVATO_API_VERSION%%.*}
kernel_minor=${TROVATO_API_VERSION#*.}

# The catalogue as one "name git rev package" line per [[plugin]] table.
entries() {
    awk '
        function flush() {
            if (seen) print (name == "" ? "-" : name), (git == "" ? "-" : git), (rev == "" ? "-" : rev), (package == "" ? "-" : package)
            seen = 0; name = git = rev = package = ""
        }
        { sub(/#.*/, ""); gsub(/^[ \t]+|[ \t]+$/, "") }
        /^\[\[plugin\]\]$/ { flush(); seen = 1; next }
        /^\[/ { flush(); next }
        seen && /^(name|git|rev|package)[ \t]*=/ {
            key = $0; sub(/[ \t]*=.*/, "", key)
            val = $0; sub(/^[^=]*=[ \t]*/, "", val); gsub(/"/, "", val)
            if (key == "name") name = val; if (key == "git") git = val
            if (key == "rev") rev = val; if (key == "package") package = val
        }
        END { flush() }
    ' "$CATALOGUE"
}

# manifest_value <key> <manifest>: a top level string, number or boolean.
manifest_value() {
    sed -n '/^\[/q; s/#.*//; s/^[[:space:]]*'"$1"'[[:space:]]*=[[:space:]]*//p' "$2" | tr -d '" \t'
}

[ -r "$CATALOGUE" ] || die "cannot read $CATALOGUE"
ENTRIES=$(entries)
[ -n "$ENTRIES" ] || die "$CATALOGUE lists no [[plugin]]"

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT"

while read -r name git rev package; do
    for field in "$name" "$git" "$rev" "$package"; do
        [ "$field" != - ] || die "$name: an entry needs name, git, rev and package"
    done
    [[ "$rev" =~ ^[0-9a-f]{40}$ ]] || die "$name: rev '$rev' is not a full 40 character commit SHA"

    src="$WORK/$name"
    git init --quiet "$src"
    git -C "$src" fetch --quiet --depth 1 "$git" "$rev"
    git -C "$src" -c advice.detachedHead=false checkout --quiet FETCH_HEAD

    manifest=$(find "$src" -name "$name.info.toml" -not -path '*/target/*' | head -n 1)
    [ -n "$manifest" ] || die "$name: no $name.info.toml at $rev"
    api=$(manifest_value api_version "$manifest")
    major=${api%%.*} minor=${api#*.}
    if ! [[ "$api" =~ ^[0-9]+\.[0-9]+$ ]] || [ "$major" != "$kernel_major" ] || [ "$minor" -gt "$kernel_minor" ]; then
        die "$name: api_version $api does not load on kernel API $TROVATO_API_VERSION (same major, minor no newer)"
    fi
    [ "$(manifest_value default_enabled "$manifest")" = false ] ||
        die "$name: the manifest must say default_enabled = false, or serve would enable it on every blog before its policy is set"

    (cd "$src" && "$CARGO" build --release --target wasm32-wasip1 --target-dir "$src/target" -p "$package")

    built="$WORK/$name.out"
    mkdir -p "$built"
    cp "$manifest" "$built/"
    cp "$src/target/wasm32-wasip1/release/${package//-/_}.wasm" "$built/$name.wasm"
    plugin_dir=$(dirname "$manifest")
    if [ -d "$plugin_dir/migrations" ]; then
        cp -R "$plugin_dir/migrations" "$built/"
    fi
    rm -rf "$src"

    rm -rf "${OUT:?}/$name"
    mv "$built" "$OUT/$name"
    echo "built $name at $rev into $OUT/$name"
done <<<"$ENTRIES"
