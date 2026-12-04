#!/usr/bin/env bash
#
# No Drupal in Trovato's own documents or user visible strings (B355d).
# Fails when the word "drupal" (any case) appears in a document or string a
# reader of Trovato sees, so Drupal's history cannot be mistaken for Trovato's
# design. The one allowed use is naming Drupal as a source system a tool reads
# (the migrator, an import format), in a document about that tool.
#
# Checked: docs/ (including docs/design/), README.md, INSTALL.md,
# CONTRIBUTING.md, KNOWN-ISSUES.md, ROADMAP.md, assets/brand/BRAND.md,
# .github/ISSUE_TEMPLATE/, templates/, translations/, crates/wit/kernel.wit
# and the manifests and docs of plugins/ (not their Rust source). Not
# CHANGELOG.md, changelog.d/, migrations, tests or Rust source comments.
#
# A line that has to stay is listed in scripts/docs-no-drupal-allowlist.txt as
#
#   <path> | <text the line contains> | <why it stays>
#
# matched by path and a fixed substring. An entry no line matches any more
# fails too, so the list cannot grow stale.
#
#   ./scripts/docs-no-drupal-check.sh           check this checkout
#   ./scripts/docs-no-drupal-check.sh <dir>     check another tree (a main export)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="${1:-$HERE/..}"
ALLOW="$HERE/docs-no-drupal-allowlist.txt"
cd "$ROOT"

files=()
while IFS= read -r f; do files+=("$f"); done < <(
    {
        find docs .github/ISSUE_TEMPLATE templates translations assets/brand -type f 2>/dev/null || true
        find plugins -type f -not -name '*.rs' -not -name '*.lock' -not -path '*/target/*' 2>/dev/null || true
        for f in README.md INSTALL.md CONTRIBUTING.md KNOWN-ISSUES.md ROADMAP.md crates/wit/kernel.wit; do
            if [[ -f "$f" ]]; then echo "$f"; fi
        done
    } | sort -u
)

allow_paths=()
allow_texts=()
if [[ -f "$ALLOW" ]]; then
    while IFS= read -r entry; do
        [[ -z "${entry//[[:space:]]/}" || "$entry" =~ ^[[:space:]]*# ]] && continue
        path="${entry%% | *}"
        rest="${entry#* | }"
        text="${rest%% | *}"
        reason="${rest#* | }"
        if [[ "$path" == "$entry" || "$text" == "$rest" || -z "${text//[[:space:]]/}" || -z "${reason//[[:space:]]/}" || "$reason" == "$rest" ]]; then
            echo "docs-no-drupal: allow list entry needs '<path> | <text> | <reason>', none of them empty: $entry" >&2
            exit 2
        fi
        allow_paths+=("$path")
        allow_texts+=("$text")
    done < "$ALLOW"
fi
used=()
for _ in "${allow_paths[@]+"${allow_paths[@]}"}"; do used+=(0); done

found=0
for f in "${files[@]+"${files[@]}"}"; do
    while IFS= read -r hit; do
        line="${hit#*:}"
        allowed=0
        for i in "${!allow_paths[@]}"; do
            if [[ "${allow_paths[$i]}" == "$f" && "$line" == *"${allow_texts[$i]}"* ]]; then
                allowed=1
                used[i]=1
            fi
        done
        if [[ "$allowed" -eq 0 ]]; then
            echo "$f:$hit"
            found=1
        fi
    done < <(grep -n -i -I 'drupal' "$f" || true)
done

stale=0
for i in "${!allow_paths[@]}"; do
    if [[ "${used[$i]}" -eq 0 ]]; then
        echo "docs-no-drupal: allow list entry matches no line any more: ${allow_paths[$i]} | ${allow_texts[$i]}" >&2
        echo "  (remove it from scripts/docs-no-drupal-allowlist.txt)" >&2
        stale=1
    fi
done

if [[ "$found" -ne 0 ]]; then
    echo "" >&2
    echo "docs-no-drupal: the lines above name Drupal. Say what Trovato does in Trovato's own" >&2
    echo "terms, with no comparison. Only a line that names Drupal as a source system a tool" >&2
    echo "reads (the migrator, an import format) belongs in scripts/docs-no-drupal-allowlist.txt," >&2
    echo "with its reason." >&2
fi
if [[ "$found" -ne 0 || "$stale" -ne 0 ]]; then
    exit 1
fi
echo "docs-no-drupal: ${#files[@]} files checked, no mention of Drupal (${#allow_paths[@]} allowed lines)."
