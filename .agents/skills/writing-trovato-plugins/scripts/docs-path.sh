#!/bin/sh
#
# Print the docs/ directory that matches the trovato-sdk this crate builds
# against.
#
# A plugin outside the Trovato tree depends on trovato-sdk by git, pinned to
# a revision, so cargo checks out the whole repository at exactly that
# commit, docs/ included. That checkout's docs describe the API the plugin
# is built against; the docs on main may describe a newer one. In the tree,
# the same answer is this checkout's docs/.
#
#   sh path/to/docs-path.sh        # run from the plugin's directory
#
# Reads `cargo metadata` (CARGO names the cargo to run, default `cargo`).
# POSIX sh and awk only.
set -eu

cargo_cmd=${CARGO:-cargo}

if ! metadata=$("$cargo_cmd" metadata --format-version 1 2> /dev/null); then
  echo "docs-path: \`cargo metadata\` failed here; run this from a crate that depends on trovato-sdk" >&2
  exit 1
fi

# The package object for trovato-sdk opens with its name and then its
# version; a dependency entry naming it is followed by "source" instead. The
# first "manifest_path" after the package opens is its own: dependencies and
# targets carry none.
manifest=$(printf '%s' "$metadata" | awk '
  { s = s $0 }
  END {
    i = index(s, "{\"name\":\"trovato-sdk\",\"version\":")
    if (i == 0) exit 1
    rest = substr(s, i)
    key = "\"manifest_path\":\""
    j = index(rest, key)
    if (j == 0) exit 1
    rest = substr(rest, j + length(key))
    print substr(rest, 1, index(rest, "\"") - 1)
  }') || manifest=""

if [ -z "$manifest" ]; then
  echo "docs-path: trovato-sdk is not a dependency of this crate, so there are no matching docs to find" >&2
  exit 1
fi

# <checkout>/crates/plugin-sdk/Cargo.toml -> <checkout>/docs
crate_dir=$(dirname "$manifest")
docs="$(dirname "$(dirname "$crate_dir")")/docs"
if [ ! -d "$docs" ]; then
  echo "docs-path: trovato-sdk comes from $crate_dir, but there is no $docs" >&2
  exit 1
fi
printf '%s\n' "$docs"
