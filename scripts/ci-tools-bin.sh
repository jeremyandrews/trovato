#!/usr/bin/env bash
#
# Builds the CI tools crate (crates/ci-tools) once and names its binaries, so
# a caller runs each check directly rather than through `cargo run`, which
# ran a Cargo build on every call: a compile in a job with no build cache,
# then a freshness check of about a third of a second on each further call
# (B575ad). Sourced, not run:
#
#   . "$ROOT/scripts/ci-tools-bin.sh"
#   ci_tools_build                     # once
#   "$CI_CHECK_IMAGE_REGISTRIES" ...   # as often as needed
#
# ci_tools_build exports one variable per binary, its name upper cased with
# `-` as `_` (ci-check-no-new-python is CI_CHECK_NO_NEW_PYTHON). Each path is
# the `executable` Cargo reports for the binary, so it is right wherever
# CARGO_TARGET_DIR puts the build. The build's diagnostics go to stderr, and
# a failed build returns non-zero with every CI_CHECK_ variable unset, so a
# caller never runs a path inherited from another build or checkout. Needs
# jq, which the GitHub runners and the Studio have. Bash 3.2 safe.

CI_TOOLS_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

ci_tools_build() {
  local json lines name path
  for name in $(compgen -v CI_CHECK_); do unset "$name"; done
  json=$(cargo build --locked --quiet --manifest-path "$CI_TOOLS_ROOT/Cargo.toml" \
    -p trovato-ci-tools --message-format=json-render-diagnostics) || return 1
  lines=$(printf '%s\n' "$json" | jq -r 'select(.reason == "compiler-artifact" and .executable != null and (.target.kind | index("bin")))
    | "\(.target.name | ascii_upcase | gsub("-"; "_"))=\(.executable)"') || return 1
  if [ -z "$lines" ]; then
    echo "ci-tools-bin.sh: cargo reported no trovato-ci-tools binary" >&2
    return 1
  fi
  while IFS='=' read -r name path; do
    export "$name=$path"
  done <<EOF
$lines
EOF
}
