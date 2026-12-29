#!/usr/bin/env bash
# The themes a run's Theme accessibility checks take, for `theme-a11y-themes`
# in ci.yml, and again for `theme-a11y-all`, which holds that job to it.
#
#   ci-theme-a11y-themes.sh RULE CHANGES [ROOT]
#
# RULE is the `themes` output of the `changes` job (crates/ci-tools,
# `changed_jobs`) and CHANGES that job's result; ROOT is the repository. Prints
# two lines, `themes=` and `left=`: the themes to check and those left to
# `main`, each a JSON array of directories under themes/ with a theme.toml.
#
# Themes are left out only on a JSON array from a job that succeeded, holding
# at least one name and only names of themes that exist. Anything else, `all`
# or an answer nobody can read, is every theme. Exits 1 when there is none.
set -euo pipefail

[ $# = 2 ] || [ $# = 3 ] || { echo "usage: ci-theme-a11y-themes.sh RULE CHANGES [ROOT]" >&2; exit 2; }
rule=$1 changes=$2 root=${3:-$(cd "$(dirname "$0")/.." && pwd)}
names=()
for f in "$root"/themes/*/theme.toml; do
  [ -f "$f" ] || continue
  dir=${f%/theme.toml}
  names+=("${dir##*/}")
done
[ ${#names[@]} -gt 0 ] || { echo "::error::no themes/*/theme.toml found" >&2; exit 1; }
all=$(jq -nc '$ARGS.positional | sort' --args "${names[@]}")

chosen=""
if [ "$changes" = success ] && [ "$rule" != all ]; then
  # Slurped, so that one value and no other, readable or not, is an answer.
  chosen=$(jq -ces --argjson all "$all" '
    select(length == 1) | .[0] | select(type == "array" and length > 0 and all(.[]; type == "string") and (. - $all) == []) | unique' \
    <<< "$rule" 2> /dev/null) || chosen=""
  if [ -z "$chosen" ]; then
    echo "::warning::the themes to check could not be read from the answer of the job Which checks this change needs; every theme is checked" >&2
  fi
fi
echo "themes=${chosen:-$all}"
echo "left=$(jq -nc --argjson all "$all" --argjson chosen "${chosen:-$all}" '$all - $chosen')"
