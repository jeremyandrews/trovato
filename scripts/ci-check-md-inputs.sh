#!/usr/bin/env bash
#
# Every Markdown file the Rust code reads from the repository must be listed
# in both of the CI workflow's trigger filters (`push` and `pull_request`).
#
#   ./scripts/ci-check-md-inputs.sh                  # this checkout
#   ./scripts/ci-check-md-inputs.sh <root> <workflow>
#
# The workflow skips Markdown-only changes, but some tests read Markdown:
# `config_admin_coverage_test` reads KNOWN-ISSUES.md, and two targets read
# docs/admin/inventory.md. A change to one of those alone would be skipped on
# the pull request and on `main`, and fail the next full run instead (B371).
# A read is `project_root().join("<path>.md")` or `repo_root().join(...)`, the
# two ways the tests find the repository. A directory of notes, whose name ends
# in `.d`, is read whole: the filters must list its `*.md` (B575cj).
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
WORKFLOW="${2:-$ROOT/.github/workflows/ci.yml}"
[ -f "$WORKFLOW" ] || { echo "::error::no such workflow: $WORKFLOW"; exit 1; }

READ=$(grep -rhoE '(project_root|repo_root)\(\)\.join\("[^"]+\.(md|d)"\)' \
  --include='*.rs' "$ROOT/crates" "$ROOT/plugins" 2> /dev/null \
  | sed -E 's/.*join\("([^"]+)"\)/\1/; s#\.d$#.d/*.md#' | sort -u || true)

# The `on:` block, up to the first top-level key after it.
TRIGGERS=$(awk '/^on:/ {on = 1; next} on && /^[a-z]/ {exit} on' "$WORKFLOW")

bad=0
set -f # a path may end in *.md
for path in $READ; do
  pattern=$(printf '%s' "$path" | sed 's/[.*]/\\&/g')
  listed=$(printf '%s\n' "$TRIGGERS" | grep -cxE "[[:space:]]*- ['\"]?${pattern}['\"]?" || true)
  if [ "$listed" -lt 2 ]; then
    echo "::error file=$WORKFLOW::a test reads $path, so both trigger filters must list it (found in $listed)"
    bad=1
  fi
done
[ "$bad" -eq 0 ] || exit 1
echo "every Markdown file the tests read triggers CI: $(printf '%s ' $READ)"
