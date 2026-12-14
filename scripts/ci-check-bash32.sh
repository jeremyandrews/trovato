#!/usr/bin/env bash
#
# Every tracked shell script must work under macOS's stock /bin/bash, 3.2,
# because the local gate and the developer scripts run there, while every
# Linux CI job runs bash 5 and sees nothing (B575h).
#
#   ./scripts/ci-check-bash32.sh              # this checkout
#   ./scripts/ci-check-bash32.sh <git work tree>
#
# A shell script is every tracked `*.sh` file and every other tracked file
# whose first line is a bash shebang (`.githooks/pre-commit` has no suffix).
# Names are read NUL separated, so a name with a space or a glob character is
# checked once, under its own name. Each script must pass two checks:
#
# 1. `$BASH32 -n` (default /bin/bash) parses it. This is what caught a case
#    pattern without its leading "(" inside a $( ), which 3.2 cannot parse.
# 2. No line outside a comment uses a construct newer than 3.2. Bash 3.2's
#    `-n` does not look inside a $( ), and `mapfile` or `declare -A` parse as
#    ordinary commands, so these fail only when the line runs. The list:
#    mapfile, readarray, `declare -A` or `-n` (and local, typeset), the case
#    modifying `${v,,}` and `${v^^}`, the `${v@Q}` transformations, a
#    negative array index, `|&`, `&>>`, the `;&` and `;;&` case terminators,
#    `[[ -v`, `wait -n`, coproc, globstar and lastpipe, EPOCHSECONDS,
#    EPOCHREALTIME, SRANDOM, BASH_ARGV0, and printf's `%(...)T`. A line that
#    only names one (in a string, for instance) ends in `# bash32: ok`.
#
# Bash 3.2 safe itself: CI runs it with /bin/bash on macOS.
set -euo pipefail

DIR="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
BASH32="${BASH32:-/bin/bash}"
cd "$DIR"

SHEBANG='^#!.*[/ ]bash( |$)'
NEWER='(^|[^[:alnum:]_])(mapfile|readarray|coproc)([^[:alnum:]_]|$)' # bash32: ok
NEWER="$NEWER"'|(^|[^[:alnum:]_])(declare|local|typeset)([[:space:]]+-[[:alpha:]]+)*[[:space:]]+-[[:alpha:]]*[An]' # bash32: ok
NEWER="$NEWER"'|\$\{[#!]?[[:alpha:]_][[:alnum:]_]*(\[[^]]*\])?(,|\^)' # bash32: ok
NEWER="$NEWER"'|\$\{[[:alpha:]_][[:alnum:]_]*(\[[^]]*\])?@[QEPAaKkUuL]\}' # bash32: ok
NEWER="$NEWER"'|\$\{[[:alpha:]_][[:alnum:]_]*\[-[0-9]+\]\}' # bash32: ok
NEWER="$NEWER"'|\|&|&>>|;;&|(^|[^;]);&' # bash32: ok
NEWER="$NEWER"'|\[\[[[:space:]]+-v[[:space:]]|(^|[^[:alnum:]_])wait[[:space:]]+-n' # bash32: ok
NEWER="$NEWER"'|shopt[[:space:]]+-s[[:space:]]+.*(globstar|lastpipe)' # bash32: ok
NEWER="$NEWER"'|EPOCHSECONDS|EPOCHREALTIME|SRANDOM|BASH_ARGV0|%\([^)]*\)T' # bash32: ok

LIST=$(mktemp)
trap 'rm -f "$LIST"' EXIT
git ls-files -z -- '*.sh' > "$LIST"
while IFS= read -r -d '' f; do
  if head -n 1 -- "$f" | grep -qE "$SHEBANG"; then
    printf '%s\0' "$f" >> "$LIST"
  fi
done < <(git grep -z -lIE "$SHEBANG" -- ':!*.sh' || true)

"$BASH32" --version | head -n 1
count=0
failed=0
while IFS= read -r -d '' f; do
  count=$((count + 1))
  if ! "$BASH32" -n -- "$f"; then
    echo "::error file=$f::does not parse under $BASH32"
    failed=1
  fi
  # Comment lines and lines marked `# bash32: ok` are skipped.
  if hits=$(grep -nE -- "$NEWER" "$f" | grep -vE '^[0-9]+:[[:space:]]*#|# bash32: ok$'); then
    while IFS= read -r hit; do
      echo "::error file=$f,line=${hit%%:*}::needs a bash newer than 3.2: ${hit#*:}"
    done <<HITS
$hits
HITS
    failed=1
  fi
done < "$LIST"

if [ "$failed" -ne 0 ]; then
  echo "Write it for bash 3.2 (docs/testing-ci.md, \"Scripts under macOS bash 3.2\")."
  exit 1
fi
echo "ci-check-bash32: $count scripts work under $BASH32"
