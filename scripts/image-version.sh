#!/usr/bin/env bash
#
# Print the version a Docker Publish run tags its image with, as the two lines
# the workflow's `version` job writes to $GITHUB_OUTPUT:
#
#   version=<X.Y.Z or X.Y.Z-nightly.N>
#   is_release=<true|false>
#
#   scripts/image-version.sh <git ref>     # e.g. refs/tags/v0.106.0, refs/heads/main
#
# A release tag push (`refs/tags/vX.Y.Z`) publishes `X.Y.Z`. Any other build is a
# nightly, and a nightly is always a SemVer prerelease, so it sorts below the
# release it heads for and never takes or passes a release's number:
#
#   - no `vMAJOR.MINOR.*` tag yet (main heads for a new minor or major):
#     `MAJOR.MINOR.0-nightly.<commits since the newest v* tag reachable from
#     HEAD>`, or since the root when there is none;
#   - after `vMAJOR.MINOR.PATCH`: `MAJOR.MINOR.(PATCH + 1)-nightly.<commits since
#     that tag>`, a prerelease of the next patch.
#
# MAJOR.MINOR comes from `[workspace.package] version` in Cargo.toml, the one
# place the version is authored. The second form used to publish the plain
# `MAJOR.MINOR.(PATCH + commits since the tag)`: `Cargo.toml` keeps the released
# version until a pull request raises it, so the first `main` push after
# v0.106.0 would have published `0.106.1`, an image that looked like a patch
# release and outranked the real one (B486). See docs/design/Versioning.md,
# "Docker images". Tested by scripts/release-scripts-test.sh.
#
# Needs the history and the tags (`fetch-depth: 0`). Run from the repository.
set -euo pipefail

ref="${1:-${GITHUB_REF:-}}"
if [ -z "$ref" ]; then
    echo "usage: scripts/image-version.sh <git ref>" >&2
    exit 2
fi

if [[ "$ref" == refs/tags/v* ]]; then
    echo "version=${ref#refs/tags/v}"
    echo "is_release=true"
    exit 0
fi

version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
if [ -z "$version" ]; then
    echo "could not read [workspace.package] version from Cargo.toml" >&2
    exit 1
fi
base="${version%.*}"

latest=$(git tag -l "v${base}.*" --merged HEAD --sort=-v:refname | grep -E "^v${base//./\\.}\.[0-9]+$" | head -1 || true)
if [ -z "$latest" ]; then
    previous=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2> /dev/null || true)
    if [ -n "$previous" ]; then
        count=$(git rev-list --count "${previous}..HEAD")
    else
        count=$(git rev-list --count HEAD)
    fi
    next="${base}.0-nightly.${count}"
else
    patch="${latest##*.}"
    since=$(git rev-list --count "${latest}..HEAD")
    next="${base}.$((patch + 1))-nightly.${since}"
fi

echo "version=${next}"
echo "is_release=false"
