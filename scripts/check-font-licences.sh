#!/usr/bin/env bash
#
# Checks the bundled fonts (docs/design/themes.md, "Fonts (part (e))"):
# every family directory carries the full text of an allowed licence, a
# SOURCE.md holding the SHA-256 of each of its fonts, and a row in
# LICENCES.md. Fails naming each family and what is wrong with it.
#
#   ./scripts/check-font-licences.sh [root]    # root defaults to static/fonts
set -euo pipefail
# Hidden files are served like any other, so every glob sees them.
shopt -s dotglob nullglob

ROOT=${1:-$(cd "$(dirname "$0")/.." && pwd)/static/fonts}

# The allowed licences: the line each one's terms start on, the SHA-256 of
# the text from that line to the end with whitespace collapsed, and its SPDX
# id. Any change to the terms changes the hash.
LICENCES=(
  "SIL OPEN FONT LICENSE Version 1.1|0339f4642e8741dea4841c236d258f360ffbe6e2cd3d032fbd0c10d1de8f58d1|OFL-1.1"
  "Apache License|0ffddef9e48f8a09aed5caf2d44f7ba1c1be2d9b8e0a6f693b1635b2d5566645|Apache-2.0"
  "Permission is hereby granted|fe2a9817987f862eaced948f0468c7f51d2fedfc48c5c505b246a49a3870e9a5|MIT"
  "Creative Commons Legal Code|05d9f1a0af61535887a399e161c9d14d1f898043b61d05fe4854ed8c6460179c|CC0-1.0"
)
ALLOWED="OFL-1.1, Apache-2.0, MIT, CC0-1.0"

# Above the terms a licence file may hold only lines starting "Copyright"
# (or ©), the licence's own pointer lines, rules and blank lines; anything
# else could add a condition the hash never sees. A copyright line names its
# holders and differs per family, so its wording is left to people.
PREAMBLE='^(Copyright|©|MIT License$|This Font Software is licensed under the SIL Open Font License, Version 1\.1\.$|This license is copied below, and is also available with a FAQ at:( https?://[^ ]+)?$|https?://[^ ]+$|-+$)'

if command -v sha256sum > /dev/null; then
  sha256() { sha256sum "$@"; }
else
  sha256() { shasum -a 256 "$@"; }
fi

allowed() { # allowed <licence file>
  local entry start
  for entry in "${LICENCES[@]}"; do
    start=${entry%%|*}
    if [ "$(awk -v start="$start" 'index($0, start) { on = 1 } on' "$1" |
      tr -s ' \t\r\n' ' ' | sed 's/^ //; s/ $//' | sha256 | cut -c1-64)" = "$(echo "$entry" | cut -d'|' -f2)" ]; then
      RE=$PREAMBLE awk -v start="$start" '
        index($0, start) { exit }
        { sub(/[ \t\r]+$/, "") }
        NF && $0 !~ ENVIRON["RE"] { bad = 1 }
        END { exit bad }' "$1"
      return
    fi
  done
  return 1
}

FAILED=0
problem() { echo "$1: $2"; FAILED=1; }

check_family() { # check_family <directory> <name>
  local dir=$1 family=$2 path file licences="" source=""
  for path in "$dir"/*; do
    file=${path##*/}
    if [ -L "$path" ]; then
      problem "$family" "$file is a symbolic link"
    elif [ "$file" = OFL.txt ] || [ "$file" = LICENSE ]; then
      licences="$licences $file"
    elif [ "$file" = SOURCE.md ]; then
      source=$path
    elif [ -f "$path" ] && [[ $file == *.woff2 ]]; then
      :
    else
      problem "$family" "$file is not a font, a licence or SOURCE.md"
    fi
  done
  [ -n "$licences" ] || problem "$family" "no licence file (OFL.txt or LICENSE)"
  for file in $licences; do
    allowed "$dir/$file" || problem "$family" "$file is not one of the allowed licences ($ALLOWED)"
  done
  if [ -z "$source" ]; then
    problem "$family" "no SOURCE.md"
  else
    for path in "$dir"/*.woff2; do
      file=${path##*/}
      [ -L "$path" ] && continue
      grep -qxF "$(cd "$dir" && sha256 "$file")" "$source" ||
        problem "$family" "$file does not match its SHA-256 in SOURCE.md"
    done
    while read -r _ file; do
      [ -e "$dir/$file" ] || [ -L "$dir/$file" ] || problem "$family" "$file is in SOURCE.md but missing"
    done < <(grep -E '^[0-9a-f]{64}  [^/]+$' "$source")
  fi
  grep -F "(\`$family\`)" "$ROOT/LICENCES.md" | grep -q '^|' || problem "$family" "no row in LICENCES.md"
}

if [ -L "$ROOT/LICENCES.md" ] || [ ! -f "$ROOT/LICENCES.md" ]; then
  echo "$ROOT/LICENCES.md is missing or a symbolic link"
  exit 1
fi
families=0
for path in "$ROOT"/*; do
  name=${path##*/}
  if [ -L "$path" ]; then
    problem "$name" "is a symbolic link"
  elif [ -d "$path" ]; then
    check_family "$path" "$name"
    families=$((families + 1))
  elif [ "$name" != LICENCES.md ] && [ "$name" != metrics.toml ]; then
    problem "$name" "is not a font family, LICENCES.md or metrics.toml"
  fi
done
[ "$families" -gt 0 ] || problem "$ROOT" "no font families"
[ "$FAILED" -eq 0 ] || exit 1
echo "$families font families, each with an allowed licence, its checksums and a row in LICENCES.md"
