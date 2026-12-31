#!/usr/bin/env bash
#
# No change raises a time limit to get itself merged (B575ch): fails when a
# number in .config/ci-budgets.txt is higher than at the base, unless the new
# line says `approved by the owner <YYYY-MM-DD>`. Lowering one is free.
#
#   ./scripts/ci-check-budget-raises.sh [<base commit>]
#
# The base is scripts/ci-changed-files.sh's when none is given. A name's number
# is its last line's, as the gates read it, so a new `suite` line counts and an
# old one does not. A new `shard<N>` line is compared with `shard`, which it
# replaces; another new name has nothing to be higher than. An approval the
# base's own line already carried is of the old number, not of the new one.
#
# The owner's approval is the owner's to give. An agent never writes that
# phrase on its own: it makes tests faster, or stops and asks.
#
# Exits 1 on a raised number, 2 when either file cannot be read. Bash 3.2 safe.
set -euo pipefail

ROOT="${BUDGETS_REPO:-$(cd "$(dirname "$0")/.." && pwd)}"
FILE=.config/ci-budgets.txt
say() { echo "::error::ci-check-budget-raises.sh: $*" >&2; exit 2; }

base=${1:-}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
if [ -n "$base" ]; then
  git -C "$ROOT" show "$base:$FILE" > "$TMP/before" 2> "$TMP/err" || say "cannot read $FILE at $base: $(cat "$TMP/err")"
else
  base="the base"
  "$ROOT/scripts/ci-changed-files.sh" --show "$FILE" > "$TMP/before" || say "cannot read $FILE at the base"
fi
[ -s "$TMP/before" ] || say "$FILE is empty at $base"
[ -s "$ROOT/$FILE" ] || say "$FILE is missing or empty"

awk -v before="$TMP/before" -v file="$FILE" '
  function approval(l) {
    if (!match(l, /approved by the owner 20[0-9][0-9]-[01][0-9]-[0-3][0-9]/)) return ""
    return substr(l, RSTART, RLENGTH)
  }
  # A line that is `<name> <number>`, whatever follows, to name and value:
  # split as the gates split it (scripts/ci-time-budgets.sh `budget`), so that
  # no line is a number here and another one there.
  function read(l,   f) {
    sub(/#.*/, "", l)
    if (split(l, f, " ") == 0) return 0
    name = f[1]; value = f[2]; sub(/\|.*/, "", value)
    return 1
  }
  BEGIN {
    while ((getline text < before) > 0) if (read(text)) { was[name] = value; wasline[name] = text }
  }
  read($0) {
    if (name !~ /^[a-z_]+[0-9]*$/) { printf "::error file=%s,line=%d::not `<name> <number>`: %s\n", file, FNR, $0; bad = 1; next }
    if (value !~ /^[0-9]+(\.[0-9]+)?$/) { printf "::error file=%s,line=%d::not a number: %s\n", file, FNR, $0; bad = 1 }
    now[name] = value; nowline[name] = $0; at[name] = FNR
  }
  END {
    for (k in now) {
      b = k
      if (!(b in was) && k ~ /^shard[0-9]+$/) b = "shard"
      if (!(b in was) || now[k] + 0 <= was[b] + 0) continue
      a = approval(nowline[k])
      if (a != "" && !(b == k && a == approval(wasline[k]))) { printf "%s: %s raised from %s to %s, %s.\n", file, k, was[b], now[k], a; continue }
      printf "::error file=%s,line=%d::%s raised from %s to %s. No pull request raises a time limit to get itself merged: make tests faster. Only the owner may, with `approved by the owner <YYYY-MM-DD>` on the new line; an agent never writes that phrase on its own, it stops and asks.\n", file, at[k], k, was[b], now[k]
      bad = 1
    }
    exit bad
  }' "$ROOT/$FILE"
echo "$FILE: no time limit is raised without the owner's approval."
