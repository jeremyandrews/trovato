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
#   sh path/to/docs-path.sh        # run from the plugin's own directory
#
# The SDK is the one this crate depends on, found through `cargo pkgid` and
# the resolve graph of `cargo metadata`, so a workspace whose members pin
# different revisions gives each member its own answer. CARGO names the
# cargo to run (default `cargo`). POSIX sh and awk only.
set -eu

cargo_cmd=${CARGO:-cargo}

if ! SELF_ID=$("$cargo_cmd" pkgid 2> /dev/null); then
  echo "docs-path: \`cargo pkgid\` failed here; run this from the directory of a crate that depends on trovato-sdk" >&2
  exit 1
fi
export SELF_ID

if ! metadata=$("$cargo_cmd" metadata --format-version 1 2> /dev/null); then
  echo "docs-path: \`cargo metadata\` failed for $SELF_ID" >&2
  exit 1
fi

# 1. This crate's node in the resolve graph lists the ids of the packages it
#    depends on; the SDK's id names it as `#trovato-sdk@<version>` (or ends in
#    `/trovato-sdk#<version>` when its directory has the crate's name).
# 2. The package with that id holds the SDK's `manifest_path`: the first one
#    after the id, since dependency and target entries carry none.
# 3. That value is a JSON string: `\"`, `\\` and `\/` are decoded, and any
#    other escape is refused rather than guessed.
# Exit 2: no SDK dependency; 3: a path this cannot decode.
manifest=$(printf '%s' "$metadata" | awk '
  function str_at(s, i,    out, c, n) {
    out = ""
    while (i <= length(s)) {
      c = substr(s, i, 1)
      if (c == "\"") return out
      if (c == "\\") {
        n = substr(s, i + 1, 1)
        if (n == "\"" || n == "\\" || n == "/") { out = out n; i += 2; continue }
        exit 3
      }
      out = out c
      i++
    }
    exit 3
  }
  { s = s $0 }
  END {
    node = "{\"id\":\"" ENVIRON["SELF_ID"] "\",\"dependencies\":["
    i = index(s, node)
    if (i == 0) exit 2
    deps = substr(s, i + length(node))
    deps = substr(deps, 1, index(deps, "]") - 1)
    n = split(deps, ids, ",")
    sdk = ""
    for (k = 1; k <= n; k++) {
      id = ids[k]
      gsub(/^"|"$/, "", id)
      if (id ~ /#trovato-sdk@/ || id ~ /\/trovato-sdk#[^\/]*$/) sdk = id
    }
    if (sdk == "") exit 2
    j = index(s, "\"id\":\"" sdk "\"")
    if (j == 0) exit 2
    rest = substr(s, j)
    key = "\"manifest_path\":\""
    m = index(rest, key)
    if (m == 0) exit 2
    print str_at(rest, m + length(key))
  }') && status=0 || status=$?

case $status in
  0) ;;
  2)
    echo "docs-path: trovato-sdk is not a dependency of $SELF_ID, so there are no matching docs to find" >&2
    exit 1
    ;;
  *)
    echo "docs-path: could not read where trovato-sdk comes from in the metadata of $SELF_ID" >&2
    exit 1
    ;;
esac

# <checkout>/crates/plugin-sdk/Cargo.toml -> <checkout>/docs
crate_dir=$(dirname "$manifest")
docs="$(dirname "$(dirname "$crate_dir")")/docs"
if [ ! -d "$docs" ]; then
  echo "docs-path: trovato-sdk comes from $crate_dir, but there is no $docs" >&2
  exit 1
fi
printf '%s\n' "$docs"
