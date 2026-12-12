#!/usr/bin/env bash
# Build every plugin in deploy/hosted/catalogue.toml, the plugins a hosted
# network runs that live in other repositories, into <out_dir>/<name>/ with
# <name>.info.toml, <name>.wasm and migrations/: the shape the kernel image
# gives its own plugins. Point PLUGINS_DIR at the image's plugins and then at
# <out_dir>.
#
# Each entry is cloned at its full commit SHA into a temporary directory and
# built there, so that repository's rust-toolchain.toml picks the compiler and
# nothing touches this workspace. An entry is refused, by name, when its SHA is
# not 40 hex characters or its api_version would not load on this kernel (the
# same rule as the kernel's: same major, minor no newer).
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
    awk -F' *= *' '
        function flush() { if (name != "") print name, git, rev, package; name = git = rev = package = "" }
        /^\[\[plugin\]\]/ { flush(); next }
        /^(name|git|rev|package) *=/ { gsub(/"/, "", $2)
            if ($1 == "name") name = $2; if ($1 == "git") git = $2
            if ($1 == "rev") rev = $2; if ($1 == "package") package = $2 }
        END { flush() }
    ' "$CATALOGUE"
}

[ -r "$CATALOGUE" ] || die "cannot read $CATALOGUE"
ENTRIES=$(entries)
[ -n "$ENTRIES" ] || die "$CATALOGUE lists no [[plugin]]"

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT"

while read -r name git rev package; do
    [[ "$rev" =~ ^[0-9a-f]{40}$ ]] || die "$name: rev '$rev' is not a full 40 character commit SHA"

    src="$WORK/$name"
    git clone --quiet "$git" "$src"
    git -C "$src" -c advice.detachedHead=false checkout --quiet "$rev"

    manifest=$(find "$src" -name "$name.info.toml" -not -path '*/target/*' | head -n 1)
    [ -n "$manifest" ] || die "$name: no $name.info.toml at $rev"
    api=$(sed -n 's/^api_version *= *"\(.*\)"/\1/p' "$manifest")
    major=${api%%.*} minor=${api#*.}
    if ! [[ "$api" =~ ^[0-9]+\.[0-9]+$ ]] || [ "$major" != "$kernel_major" ] || [ "$minor" -gt "$kernel_minor" ]; then
        die "$name: api_version $api does not load on kernel API $TROVATO_API_VERSION (same major, minor no newer)"
    fi

    (cd "$src" && "$CARGO" build --release --target wasm32-wasip1 --target-dir "$src/target" -p "$package")

    rm -rf "${OUT:?}/$name"
    mkdir -p "$OUT/$name"
    cp "$manifest" "$OUT/$name/"
    cp "$src/target/wasm32-wasip1/release/${package//-/_}.wasm" "$OUT/$name/$name.wasm"
    plugin_dir=$(dirname "$manifest")
    if [ -d "$plugin_dir/migrations" ]; then
        cp -R "$plugin_dir/migrations" "$OUT/$name/"
    fi
    echo "built $name at $rev into $OUT/$name"
done <<<"$ENTRIES"
