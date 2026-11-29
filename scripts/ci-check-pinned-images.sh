#!/usr/bin/env bash
#
# Every base image a Dockerfile builds from is pinned by digest (BG16,
# decision 9), so a rebuild of the same commit gets the same bytes and a
# moved tag upstream changes nothing until a pull request moves the digest.
# A FROM may name an earlier stage of the same file instead.
#
#   ./scripts/ci-check-pinned-images.sh [Dockerfile ...]
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
if [ "$#" = 0 ]; then
    set -- "$root/Dockerfile"
fi
status=0
for file in "$@"; do
    # A missing or unreadable file must fail, not read as "nothing unpinned".
    [ -f "$file" ] && [ -r "$file" ] || { echo "cannot read $file" >&2; exit 2; }
    grep -qiE '^[[:space:]]*FROM[[:space:]]' "$file" || { echo "$file has no FROM line" >&2; exit 2; }
    stages=" "
    while IFS= read -r line; do
        # FROM [--platform=...] <image> [AS <name>]
        read -r -a words <<<"$line"
        i=1
        [[ "${words[$i]:-}" == --platform=* ]] && i=2
        image="${words[$i]:-}"
        stage="${words[$((i + 2))]:-}"
        if [[ "$stages" == *" $image "* ]]; then
            :
        elif ! [[ "$image" =~ @sha256:[0-9a-f]{64}$ ]]; then
            echo "$file: not pinned by digest: $line"
            status=1
        fi
        if [ -n "$stage" ]; then
            stages+="$stage "
        fi
    done < <(grep -iE '^[[:space:]]*FROM[[:space:]]' "$file")
done
if [ "$status" = 0 ]; then
    echo "every FROM is pinned by digest or names a stage: $*"
fi
exit "$status"
