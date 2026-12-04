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
# .github/ISSUE_TEMPLATE/, templates/, translations/, crates/wit/kernel.wit,
# the manifests, docs and templates of plugins/, and the string literals in
# the Rust source of crates/*/src and plugins/*/src (a message a user can see;
# a line that is only a comment, or a test file, is not checked). Not
# CHANGELOG.md, changelog.d/, migrations or tests.
#
# A line that has to stay is listed in scripts/docs-no-drupal-allowlist.txt as
#
#   <path> | <the whole line, exactly> | <why it stays>
#
# matched by path and the full text of the line (surrounding blanks ignored),
# so a line that is edited stops being allowed. An entry no line matches any
# more fails too, so the list cannot grow stale.
#
#   ./scripts/docs-no-drupal-check.sh                    check this checkout
#   ./scripts/docs-no-drupal-check.sh <dir>              check another tree
#   ./scripts/docs-no-drupal-check.sh <dir> <allowlist>  and use another list
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="${1:-$HERE/..}"
ALLOW="${2:-$HERE/docs-no-drupal-allowlist.txt}"
case "$ALLOW" in /*) ;; *) ALLOW="$PWD/$ALLOW" ;; esac
cd "$ROOT"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

list_files() {
    local p d dirs=()
    for p in README.md INSTALL.md CONTRIBUTING.md KNOWN-ISSUES.md ROADMAP.md crates/wit/kernel.wit assets/brand/BRAND.md; do
        if [[ -e "$p" ]]; then printf '%s\0' "$p"; fi
    done
    for d in docs .github/ISSUE_TEMPLATE templates translations; do
        if [[ -d "$d" ]]; then dirs+=("$d"); fi
    done
    if [[ ${#dirs[@]} -gt 0 ]]; then find "${dirs[@]}" -type f -print0; fi
    if [[ -d plugins ]]; then
        find plugins -type f \( -name '*.info.toml' -o -name '*.md' -o -name '*.html' -o -name '*.component.toml' \) \
            -not -path '*/target/*' -not -path '*/node_modules/*' -not -path '*/migrations/*' -not -path '*/tests/*' -print0
    fi
}
list_rust() {
    local d dirs=()
    for d in crates/*/src plugins/*/src; do
        if [[ -d "$d" ]]; then dirs+=("$d"); fi
    done
    if [[ ${#dirs[@]} -gt 0 ]]; then
        find "${dirs[@]}" -type f -name '*.rs' -not -path '*/tests/*' -not -path '*/migrations/*' \
            -not -name '*_test.rs' -not -name '*_tests.rs' -not -name 'tests.rs' -print0
    fi
}

list_files | sort -zu > "$TMP/files"
list_rust | sort -zu > "$TMP/rust"
nfiles=$(tr -cd '\0' < "$TMP/files" | wc -c)
nrust=$(tr -cd '\0' < "$TMP/rust" | wc -c)

# One grep per batch of files, not one per file. grep exits 1 for "no match",
# which is fine; any other status (an unreadable file) makes the check fail.
batch_grep() { # batch_grep <NUL list> <pattern>: prints path:line:text
    xargs -0 -r sh -c 'grep -H -n -i -I -E -e "$0" -- "$@"; s=$?; if [ "$s" -gt 1 ]; then exit 125; fi' "$2" < "$1"
}
batch_grep "$TMP/files" 'drupal' > "$TMP/hits" ||
    { echo "docs-no-drupal: could not read every in scope file" >&2; exit 2; }
# In Rust only a string literal naming Drupal counts; identifiers and comments do not.
batch_grep "$TMP/rust" '"[^"]*drupal[^"]*"' > "$TMP/rusthits" ||
    { echo "docs-no-drupal: could not read every Rust file" >&2; exit 2; }
grep -v -E '^[^:]+:[0-9]+:[[:space:]]*//' "$TMP/rusthits" >> "$TMP/hits" || true

trim() { local v="$1"; v="${v#"${v%%[![:space:]]*}"}"; v="${v%"${v##*[![:space:]]}"}"; printf '%s' "$v"; }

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
        allow_texts+=("$(trim "$text")")
    done < "$ALLOW"
fi
used=()
for _ in "${allow_paths[@]+"${allow_paths[@]}"}"; do used+=(0); done

found=0
while IFS= read -r hit; do
    [[ -z "$hit" ]] && continue
    f="${hit%%:*}"
    rest="${hit#*:}"
    line="$(trim "${rest#*:}")"
    allowed=0
    for i in "${!allow_paths[@]}"; do
        if [[ "${allow_paths[$i]}" == "$f" && "$line" == "${allow_texts[$i]}" ]]; then
            allowed=1
            used[i]=1
        fi
    done
    if [[ "$allowed" -eq 0 ]]; then
        echo "$hit"
        found=1
    fi
done < "$TMP/hits"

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
echo "docs-no-drupal: $((nfiles + nrust)) files checked, no mention of Drupal (${#allow_paths[@]} allowed lines)."
