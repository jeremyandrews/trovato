#!/usr/bin/env bash
#
# The attribution guard (BG108): finds lines that credit an AI tool in a
# commit message, a pull request title or body, and commits whose author or
# committer is the tool, using the patterns in .config/attribution-patterns.txt
# (override with ATTRIBUTION_PATTERNS). One script for every layer:
#
#   attribution-check.sh strip <file>
#       The commit-msg hook (.githooks/commit-msg): deletes every matching
#       line from the message file, printing each to stderr, then squeezes
#       the blank lines that leaves and drops trailing ones, and checks the
#       result again. A message with no match is left byte for byte. Lines
#       after a `git commit -v` scissors line are stripped too: git drops
#       them, except under --cleanup=verbatim, where they are the message.
#   attribution-check.sh check-text <label> [<file>]
#       Prints `<label>: <line>` for each matching line of the file (standard
#       input when none is named). CR line ends are ignored.
#   attribution-check.sh check-range <base> <head>
#       Every commit in base..head, merge commits included: its message
#       lines, then its author and committer. One git log and a fixed number
#       of greps, however many commits.
#   attribution-check.sh ci
#       The Attribution workflow: reads GITHUB_EVENT_NAME and
#       GITHUB_EVENT_PATH. A pull request: its commits (base..head), title
#       and body. A push: the pushed range, before..after, or the pushed
#       commit alone when there is no before.
#
# Exits 0 when nothing matches, 1 when something does (each hit printed),
# 2 on a usage error, a missing commit, an unusable pattern file or a failed
# grep; a message is never rewritten after a failure.
# Needs git, grep, awk and, for `ci`, jq. scripts/attribution-check-test.sh
# tests it.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
PATTERNS=${ATTRIBUTION_PATTERNS:-$ROOT/.config/attribution-patterns.txt}
export LC_ALL=C

die() { echo "attribution-check: $*" >&2; exit 2; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# grep, where finding nothing (status 1) is an answer and anything above it
# is an error that stops the check.
grep_ok() {
  local st=0
  grep "$@" || st=$?
  [ "$st" -le 1 ] || die "grep failed with status $st"
  return 0
}

# Splits the pattern file into one grep -f file per kind, and refuses a file
# with no line pattern or with a pattern grep cannot compile.
load_patterns() {
  [ -r "$PATTERNS" ] || die "cannot read the pattern file $PATTERNS"
  : > "$WORK/line.re"; : > "$WORK/name.re"; : > "$WORK/email.re"
  local kind re raw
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

# Prints the matching lines of file $2, prefixed with $1.
text_hits() {
  tr -d '\r' < "$2" > "$WORK/text"
  grep_ok -iE -f "$WORK/line.re" "$WORK/text" > "$WORK/text.hits"
  sed "s|^|$1: |" "$WORK/text.hits"
}

commit_exists() { git rev-parse -q --verify "$1^{commit}" > /dev/null 2>&1; }

# Prints every hit in the commits git log selects with arguments "$@": message
# lines as `<sha> message: <line>`, then `<sha> author: <name> <<email>>` and
# the same for the committer. Each line of every message goes to one file and
# its commit to the same line of another, so one grep scans them all.
log_hits() {
  git log --format='%x01%H%x09%an%x09%ae%x09%cn%x09%ce%n%B' "$@" > "$WORK/log"
  tr -d '\r' < "$WORK/log" | awk -F '\t' -v body="$WORK/body" -v shas="$WORK/shas" -v ids="$WORK/ids" '
    /^\001/ { sha = substr($1, 2); print sha "\t" $2 "\t" $3 "\t" $4 "\t" $5 > ids; next }
    { print > body; print sha > shas }
  '
  touch "$WORK/body" "$WORK/shas" "$WORK/ids"
  grep_ok -n -iE -f "$WORK/line.re" "$WORK/body" > "$WORK/body.hits"
  awk -v shas="$WORK/shas" '
    BEGIN { while ((getline s < shas) > 0) sha[++n] = s }
    { i = index($0, ":"); k = substr($0, 1, i - 1) + 0; print sha[k] " message: " substr($0, i + 1) }
  ' "$WORK/body.hits"
  # Identities: names and addresses one per line, in ids order, then the
  # numbers of the lines that match.
  : > "$WORK/id.hits"
  local field kind
  for field in 2:name 3:email 4:name 5:email; do
    kind=${field#*:}
    [ -s "$WORK/$kind.re" ] || continue
    cut -f "${field%%:*}" "$WORK/ids" > "$WORK/col"
    grep_ok -n -iE -f "$WORK/$kind.re" "$WORK/col" | cut -d: -f1 | sed "s|$|:${field%%:*}|" >> "$WORK/id.hits"
  done
  awk -F '\t' -v hits="$WORK/id.hits" '
    BEGIN { while ((getline h < hits) > 0) { split(h, p, ":"); f = (p[2] <= 3) ? "a" : "c"; hit[p[1] ":" f] = 1 } }
    {
      if (hit[NR ":a"]) print $1 " author: " $2 " <" $3 ">"
      if (hit[NR ":c"]) print $1 " committer: " $4 " <" $5 ">"
    }
  ' "$WORK/ids"
}

range_hits() { # <base> <head>
  commit_exists "$1" || die "no commit $1 (is the history fetched?)"
  commit_exists "$2" || die "no commit $2 (is the history fetched?)"
  log_hits "$1..$2"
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
    [ -r "$msg" ] || die "cannot read $msg"
    grep_ok -iE -f "$WORK/line.re" "$msg" > "$WORK/removed"
    [ -s "$WORK/removed" ] || exit 0
    sed 's|^|commit-msg: removed: |' "$WORK/removed" >&2
    grep_ok -viE -f "$WORK/line.re" "$msg" | cat -s |
      awk '{ l[NR] = $0 } END { n = NR; while (n > 0 && l[n] ~ /^[[:space:]]*$/) n--; for (i = 1; i <= n; i++) print l[i] }' \
      > "$WORK/stripped"
    grep_ok -iE -f "$WORK/line.re" "$WORK/stripped" > "$WORK/left"
    [ ! -s "$WORK/left" ] || die "attribution left after stripping: $(head -n 1 "$WORK/left")"
    cat "$WORK/stripped" > "$msg"
    ;;
  check-text)
    [ $# -eq 2 ] || [ $# -eq 3 ] || die "usage: $0 check-text <label> [<file>]"
    load_patterns
    if [ $# -eq 3 ]; then src=$3; else cat > "$WORK/stdin"; src=$WORK/stdin; fi
    [ -r "$src" ] || die "cannot read $src"
    text_hits "$2" "$src" > "$WORK/hits"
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
        jq -r '.pull_request.title // ""' "$event" > "$WORK/title"
        jq -r '.pull_request.body // ""' "$event" > "$WORK/prbody"
        text_hits title "$WORK/title" >> "$WORK/hits"
        text_hits body "$WORK/prbody" >> "$WORK/hits"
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
            log_hits -1 "$after" >> "$WORK/hits"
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
