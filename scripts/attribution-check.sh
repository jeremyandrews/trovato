#!/usr/bin/env bash
#
# The attribution guard (BG108): finds lines that credit an AI tool in a
# commit message, a pull request title or body, and commits whose author or
# committer is the tool, using the patterns in .config/attribution-patterns.txt
# (override with ATTRIBUTION_PATTERNS). One script for every layer:
#
#   attribution-check.sh strip <file>
#       The commit-msg hook (.githooks/commit-msg): deletes every matching
#       line from the message file, then squeezes the blank lines that leaves
#       and drops trailing ones. A message with no match is left byte for
#       byte. Everything from a `git commit -v` scissors line on is kept.
#   attribution-check.sh check-text <label> [<file>]
#       Prints `<label>: <line>` for each matching line of the file (standard
#       input when none is named). CR line ends are ignored.
#   attribution-check.sh check-range <base> <head>
#       Every commit in base..head, merge commits included: its message
#       lines, then its author and committer.
#   attribution-check.sh ci
#       The Attribution workflow: reads GITHUB_EVENT_NAME and
#       GITHUB_EVENT_PATH. A pull request: its commits (base..head), title
#       and body. A push: the pushed range, before..after, or the pushed
#       commit alone when there is no before.
#
# Exits 0 when nothing matches, 1 when something does (each hit printed),
# 2 on a usage error, a missing commit or an unusable pattern file.
# Needs git, grep and, for `ci`, jq. scripts/attribution-check-test.sh tests it.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
PATTERNS=${ATTRIBUTION_PATTERNS:-$ROOT/.config/attribution-patterns.txt}
export LC_ALL=C

die() { echo "attribution-check: $*" >&2; exit 2; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# Splits the pattern file into one grep -f file per kind, and refuses a file
# with no line pattern or with a pattern grep cannot compile.
load_patterns() {
  [ -r "$PATTERNS" ] || die "cannot read the pattern file $PATTERNS"
  : > "$WORK/line.re"; : > "$WORK/name.re"; : > "$WORK/email.re"
  local kind re
  while IFS= read -r raw || [ -n "$raw" ]; do
    case "$raw" in ''|'#'*) continue ;; esac
    kind=${raw%% *}
    re=${raw#* }
    case "$kind" in
      line|name|email) printf '%s\n' "$re" >> "$WORK/$kind.re" ;;
      *) die "unknown pattern kind '$kind' in $PATTERNS" ;;
    esac
  done < "$PATTERNS"
  [ -s "$WORK/line.re" ] || die "no line pattern in $PATTERNS"
  for kind in line name email; do
    [ -s "$WORK/$kind.re" ] || continue
    local st=0
    grep -iE -f "$WORK/$kind.re" /dev/null > /dev/null 2>&1 || st=$?
    [ "$st" -le 1 ] || die "a $kind pattern in $PATTERNS does not compile"
  done
}

# Prints the matching lines of stdin, prefixed with $1.
text_hits() {
  tr -d '\r' | { grep -iE -f "$WORK/line.re" || true; } | sed "s|^|$1: |"
}

# Prints "<role>: <name> <<email>>" when the identity is the tool's.
identity_hit() { # <role> <name> <email>
  local hit=0
  if [ -s "$WORK/name.re" ] && printf '%s\n' "$2" | grep -qiE -f "$WORK/name.re"; then hit=1; fi
  if [ -s "$WORK/email.re" ] && printf '%s\n' "$3" | grep -qiE -f "$WORK/email.re"; then hit=1; fi
  if [ "$hit" = 1 ]; then printf '%s: %s <%s>\n' "$1" "$2" "$3"; fi
}

commit_exists() { git rev-parse -q --verify "$1^{commit}" > /dev/null 2>&1; }

# Prints every hit in the commits named on stdin, one SHA per line.
commits_hits() {
  local sha
  while read -r sha; do
    [ -n "$sha" ] || continue
    git log -1 --format=%B "$sha" | text_hits "$sha message"
    identity_hit author "$(git log -1 --format=%an "$sha")" "$(git log -1 --format=%ae "$sha")" | sed "s|^|$sha |"
    identity_hit committer "$(git log -1 --format=%cn "$sha")" "$(git log -1 --format=%ce "$sha")" | sed "s|^|$sha |"
  done
}

range_hits() { # <base> <head>
  commit_exists "$1" || die "no commit $1 (is the history fetched?)"
  commit_exists "$2" || die "no commit $2 (is the history fetched?)"
  git rev-list "$1..$2" | commits_hits
}

# Prints the hits in $1 and exits 1 if there are any, 0 if not.
report() {
  if [ -s "$1" ]; then
    cat "$1"
    return 1
  fi
  return 0
}

mode=${1:-}
case "$mode" in
  strip)
    [ $# -eq 2 ] || die "usage: $0 strip <file>"
    load_patterns
    msg=$2
    # The message proper, and what a scissors line starts (kept as it is).
    awk -v head="$WORK/head" -v tail="$WORK/tail" '
      /^# -+ >8 -+$/ { cut = 1 }
      { if (cut) print > tail; else print > head }
    ' "$msg"
    touch "$WORK/head" "$WORK/tail"
    if ! grep -qiE -f "$WORK/line.re" "$WORK/head"; then exit 0; fi
    { grep -viE -f "$WORK/line.re" "$WORK/head" || true; } | cat -s |
      awk '{ l[NR] = $0 } END { n = NR; while (n > 0 && l[n] ~ /^[[:space:]]*$/) n--; for (i = 1; i <= n; i++) print l[i] }' \
      > "$WORK/stripped"
    cat "$WORK/tail" >> "$WORK/stripped"
    cat "$WORK/stripped" > "$msg"
    ;;
  check-text)
    [ $# -eq 2 ] || [ $# -eq 3 ] || die "usage: $0 check-text <label> [<file>]"
    load_patterns
    if [ $# -eq 3 ]; then text_hits "$2" < "$3"; else text_hits "$2"; fi > "$WORK/hits"
    report "$WORK/hits"
    ;;
  check-range)
    [ $# -eq 3 ] || die "usage: $0 check-range <base> <head>"
    load_patterns
    range_hits "$2" "$3" > "$WORK/hits"
    report "$WORK/hits"
    ;;
  ci)
    [ $# -eq 1 ] || die "usage: $0 ci"
    load_patterns
    event=${GITHUB_EVENT_PATH:-}
    [ -r "$event" ] || die "GITHUB_EVENT_PATH names no readable file"
    : > "$WORK/hits"
    case "${GITHUB_EVENT_NAME:-}" in
      pull_request|pull_request_target)
        base=$(jq -r '.pull_request.base.sha' "$event")
        head=$(jq -r '.pull_request.head.sha' "$event")
        jq -r '.pull_request.title // ""' "$event" | text_hits title >> "$WORK/hits"
        jq -r '.pull_request.body // ""' "$event" | text_hits body >> "$WORK/hits"
        echo "Checking the title, the body and the commits in $base..$head"
        range_hits "$base" "$head" >> "$WORK/hits"
        ;;
      push)
        before=$(jq -r '.before' "$event")
        after=$(jq -r '.after' "$event")
        case "$before" in
          ''|null|*[!0]*)
            echo "Checking the pushed commits in $before..$after"
            range_hits "$before" "$after" >> "$WORK/hits"
            ;;
          *)
            # A new branch: no before to start from, and never the root.
            echo "Checking the pushed commit $after"
            commit_exists "$after" || die "no commit $after"
            git rev-parse "$after^{commit}" | commits_hits >> "$WORK/hits"
            ;;
        esac
        ;;
      *) die "event '${GITHUB_EVENT_NAME:-}' is not pull_request or push" ;;
    esac
    if ! report "$WORK/hits"; then
      {
        echo
        echo "The lines above credit an AI tool, which this repository does not"
        echo "carry (CONTRIBUTING.md, AI-assisted contributions). Edit the title or"
        echo "body to remove them. A commit that carries one must not reach main:"
        echo "build the branch again without it (for example one new commit on a"
        echo "fresh branch from main) and open the pull request from that. Setting"
        echo "'git config core.hooksPath .githooks' strips such lines as you commit."
      } >&2
      exit 1
    fi
    echo "No attribution found."
    ;;
  *)
    die "usage: $0 strip <file> | check-text <label> [<file>] | check-range <base> <head> | ci"
    ;;
esac
