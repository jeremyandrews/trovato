#!/usr/bin/env bash
#
# Check the plugin SDK's public surface against the last release, exactly as
# CI's `SDK Semver Gate` job does: the job calls this script, and so does
# docs/RELEASING.md, so the two cannot drift apart again.
#
#   scripts/semver-check.sh                         # against the newest v* tag reachable from HEAD
#   scripts/semver-check.sh <base-rev>              # against the newest v* tag reachable from <base-rev>
#   scripts/semver-check.sh --baseline-rev <rev>    # against <rev> itself (a tag, a SHA)
#   scripts/semver-check.sh --print-baseline [<base-rev>]  # print the baseline it would use, and stop
#
# What is checked: `trovato-sdk` and `trovato-sdk-macros`, the two crates a
# plugin compiles against, with `cargo semver-checks check-release`.
#
# The baseline is the newest `v*` tag reachable from the base, not the base
# itself. Comparing against the merge base compared a change with other changes
# of the same unreleased version: once the version had been raised for a cycle,
# every later SDK change in that cycle read as "0.105.0 -> 0.105.0 (no change)"
# and failed, though no plugin author had ever been handed the API it changed
# (PR #178). What a plugin can be broken against is what was released. With no
# `v*` tag reachable the base commit itself is the baseline. CI passes the pull
# request's base, or the push's previous commit; a base that is empty, all
# zeros or not a commit here falls back to HEAD~1, and on the root commit there
# is nothing to compare, so the check passes. `--baseline-rev` is always
# needed: with none, cargo-semver-checks looks for a baseline on crates.io, and
# `trovato-sdk` is not published there.
#
# PRE-1.0: while the version is 0.x, cargo-semver-checks treats a MINOR bump as
# allowing a break, so across a 0.x minor bump it does not fail one. The frozen
# contract is then held by `#[non_exhaustive]` and by review. See
# docs/design/Versioning.md.
#
# THE TOOLCHAIN IS PINNED, and it must stay pinned. cargo-semver-checks reads
# rustdoc JSON, which is nightly only, and rustdoc's JSON format version is
# unstable and bumps without notice; cargo-semver-checks reads only the formats a
# released version knows. A floating `nightly` broke the gate on a commit that
# changed nothing, between 2026-07-27 (last green, run 30304475649) and
# 2026-07-31 (run 30615091502), with
#   error: unsupported rustdoc format v61 (supported formats are v56, v57, v60)
# nightly-2026-07-27 emits format_version 60, which cargo-semver-checks v0.49.0
# (2026-07-18) and later read. Nightly is used only to extract the API surface;
# the crates still target stable.
#
# UNPIN PROTOCOL: when a cargo-semver-checks release supports the format a newer
# nightly emits, move TOOLCHAIN forward to a nightly of that era and record the
# new (toolchain date, format version, tool version) triple here. Verify with:
#   cargo +<nightly> rustdoc -p trovato-sdk -Z unstable-options \
#     --output-format json && jq .format_version target/doc/trovato_sdk.json
# cargo-semver-checks itself is left floating in CI, so a release that adds the
# newer format arrives on its own.
#
# Needs the tags and the history that reaches them, rustup, and
# cargo-semver-checks (`cargo install cargo-semver-checks --locked`).
set -euo pipefail

TOOLCHAIN=nightly-2026-07-27

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

baseline=""
base=""
print_only=""
if [ "${1:-}" = "--print-baseline" ]; then
    print_only=1
    shift
fi
# No argument means HEAD. An argument that is given but empty is a CI event
# with no base, and takes the HEAD~1 fallback below, so it never compares HEAD
# with itself.
if [ "$#" -eq 0 ]; then
    base=HEAD
else
    case "$1" in
        --baseline-rev)
            baseline="${2:?--baseline-rev needs a revision}"
            ;;
        -h | --help)
            sed -n '2,26p' "$0"
            exit 0
            ;;
        *)
            base="$1"
            ;;
    esac
fi

if [ -z "$baseline" ]; then
    if [ -z "$base" ] || [ "$base" = "0000000000000000000000000000000000000000" ] ||
        ! git cat-file -e "${base}^{commit}" 2> /dev/null; then
        if ! base="$(git rev-parse --verify --quiet HEAD~1)"; then
            echo "No baseline commit (root commit); nothing to compare. Skipping."
            exit 0
        fi
    fi
    base="$(git rev-parse --verify "${base}^{commit}")"
    if release="$(git describe --tags --abbrev=0 --match 'v[0-9]*' "$base" 2> /dev/null)"; then
        baseline="$release"
    else
        echo "No released v* tag reachable from $base; comparing against $base itself."
        baseline="$base"
    fi
fi

if [ -n "$print_only" ]; then
    echo "$baseline"
    exit 0
fi

if ! cargo semver-checks --version > /dev/null 2>&1; then
    echo "cargo-semver-checks is not installed: cargo install cargo-semver-checks --locked" >&2
    exit 2
fi
if ! rustup run "$TOOLCHAIN" rustc --version > /dev/null 2>&1; then
    rustup toolchain install "$TOOLCHAIN" --profile minimal
fi

echo "cargo-semver-checks $(cargo semver-checks --version | awk '{print $2}'), toolchain $TOOLCHAIN"
echo "baseline rev: $baseline${base:+ (base $base)}"
# RUSTUP_TOOLCHAIN overrides rust-toolchain.toml's pinned stable for this
# command alone, so the tool can emit rustdoc JSON.
RUSTUP_TOOLCHAIN="$TOOLCHAIN" cargo semver-checks check-release \
    --baseline-rev "$baseline" \
    --package trovato-sdk \
    --package trovato-sdk-macros
