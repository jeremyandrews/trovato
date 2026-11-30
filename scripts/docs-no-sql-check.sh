#!/usr/bin/env bash
#
# No SQL in user facing docs (B341). Fails when a Markdown file a site
# builder or operator reads holds a statement that writes to the database
# (INSERT INTO, UPDATE ... SET, DELETE FROM, ALTER/CREATE/DROP of a table,
# index, database, role or extension, TRUNCATE, COPY ... FROM, GRANT) or a
# `psql` command. Every setting those docs ask for has an admin page, a
# `trovato` command or a config YAML file; the audit behind this is
# docs/design/no-sql-in-docs.md.
#
# Checked: docs/ (not docs/design/), README.md, INSTALL.md, UPGRADING.md,
# demo/ and every plugin's README.md. Not CHANGELOG.md, which is history.
#
# A line that has to stay (a plugin author's install SQL, the kernel's own
# migration contract, a one time Postgres setup step) is listed in
# scripts/docs-no-sql-allowlist.txt as
#
#   <path> | <text the line contains> | <why it stays>
#
# matched by path and a fixed substring, so moving the line keeps it allowed
# and changing it makes it fail again. An entry no line matches any more
# fails too, so the list cannot grow stale.
#
#   ./scripts/docs-no-sql-check.sh           check this checkout
#   ./scripts/docs-no-sql-check.sh <dir>     check another tree (a main export)
set -euo pipefail

ROOT="${1:-.}"
ALLOW="$(cd "$(dirname "$0")" && pwd)/docs-no-sql-allowlist.txt"
cd "$ROOT"

files=()
while IFS= read -r f; do files+=("$f"); done < <(
    {
        find docs -name '*.md' -not -path 'docs/design/*' 2>/dev/null || true
        find demo -name '*.md' 2>/dev/null || true
        find plugins -mindepth 2 -maxdepth 2 -name README.md 2>/dev/null || true
        for f in README.md INSTALL.md UPGRADING.md; do
            if [[ -f "$f" ]]; then echo "$f"; fi
        done
    } | sort -u
)

# Upper case keywords only: the prose "update the page, then set ..." is not
# SQL. `UPDATE <table>` alone at the end of a line counts, for a statement
# that puts SET on the next line.
PATTERN='\b(INSERT[[:space:]]+INTO|DELETE[[:space:]]+FROM|ALTER[[:space:]]+(TABLE|INDEX|ROLE|USER|SYSTEM|DATABASE)|(CREATE|DROP)[[:space:]]+(TABLE|(UNIQUE[[:space:]]+)?INDEX|DATABASE|ROLE|USER|EXTENSION|SCHEMA)|TRUNCATE[[:space:]]+(TABLE[[:space:]]+)?[a-z_"]|COPY[[:space:]]+[a-z_"][a-z_0-9."]*[[:space:]]+FROM|GRANT[[:space:]]+(ALL|SELECT|INSERT|UPDATE|DELETE)\b|UPDATE[[:space:]]+[a-z_"][a-z_0-9."]*([[:space:]]+SET\b|[[:space:]]*$))|(^|[^a-z_-])psql([[:space:]]|`|$)'

# The allow list, without comments and blank lines.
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
            echo "docs-no-sql: allow list entry needs '<path> | <text> | <reason>', none of them empty: $entry" >&2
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
    done < <(grep -nE "$PATTERN" "$f" || true)
done

stale=0
for i in "${!allow_paths[@]}"; do
    if [[ "${used[$i]}" -eq 0 ]]; then
        echo "docs-no-sql: allow list entry matches no line any more: ${allow_paths[$i]} | ${allow_texts[$i]}" >&2
        echo "  (the doc no longer needs it: remove it from scripts/docs-no-sql-allowlist.txt)" >&2
        stale=1
    fi
done

if [[ "$found" -ne 0 ]]; then
    echo "" >&2
    echo "docs-no-sql: the lines above tell a reader to write to the database by hand." >&2
    echo "Point at the admin page, a trovato command or a config YAML file instead." >&2
    echo "If the setting has none of those, the setting is what is missing: add it (or" >&2
    echo "record the gap in docs/design/no-sql-in-docs.md) rather than allow the SQL." >&2
    echo "Only a line that is not a hand edit at all (a plugin migration, the kernel's own" >&2
    echo "migration contract, setup before Trovato exists) belongs in" >&2
    echo "scripts/docs-no-sql-allowlist.txt, with its reason. Rerun: ./scripts/docs-no-sql-check.sh" >&2
fi
if [[ "$found" -ne 0 || "$stale" -ne 0 ]]; then
    exit 1
fi
echo "docs-no-sql: ${#files[@]} files checked, no SQL that writes and no psql (${#allow_paths[@]} allowed lines)."
