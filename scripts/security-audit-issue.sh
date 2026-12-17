#!/usr/bin/env bash
#
# The one GitHub issue that says the advisory database reports a live
# vulnerability against `main`, shared by the two workflows that can find one:
#
#   .github/workflows/security-audit.yml     the daily live audit of `main`
#   .github/workflows/advisory-pin-bump.yml  the daily move of the advisory pin
#
# A red scheduled run reaches nobody: it sits in the Actions tab until someone
# happens to look. So either workflow, on a failing audit, opens this issue or
# comments on the one already open, and on a passing audit closes it. One issue
# at a time, found by its label rather than by guessing at a title, so the two
# workflows never file two issues about the same advisory.
#
#   scripts/security-audit-issue.sh findings LOG    # the advisories in a cargo-audit log, as Markdown
#   scripts/security-audit-issue.sh open BODY_FILE  # open the issue, or comment on the open one
#   scripts/security-audit-issue.sh close MESSAGE   # close the open issue, if there is one
#
# `open` and `close` call `gh`, which reads its token from GH_TOKEN and the
# repository from GH_REPO or the checkout it runs in.
set -euo pipefail

title="Security audit: live advisories on main"
label="security-audit"

die() {
    echo "security-audit-issue: $*" >&2
    exit 1
}

# The advisories in a cargo-audit log, one Markdown bullet each.
findings() {
    local log="$1"
    [ -f "$log" ] || die "no such log: $log"
    # Parse a copy with ANSI escapes removed, never the raw log. Whether cargo
    # colourises depends on CARGO_TERM_COLOR, a cargo config, or a future
    # cargo-audit default, none of which this parser should be answerable to.
    # The escapes sit between the start of the line and the label, so they defeat
    # every `^Label:` anchor below: cargo-audit wraps every label, so the line a
    # reader sees as `Crate:     wasmtime` is really `ESC[0mESC[0mESC[1mESC[31m
    # Crate:    ESC[0m wasmtime`. Bash expands the \033 here, so the expression is
    # the same under GNU and BSD sed.
    #
    # A vulnerability block carries no `Warning:` line; an unmaintained, unsound
    # or yanked block does. Only the vulnerabilities are worth waking someone for,
    # and they are what the issue names.
    local out
    out="$(sed $'s/\033\\[[0-9;?]*[ -\/]*[@-~]//g' "$log" | awk '
        BEGIN { RS = ""; FS = "\n" }
        /(^|\n)Crate:/ && !/(^|\n)Warning:/ {
            crate = id = severity = solution = ""
            for (i = 1; i <= NF; i++) {
                if ($i ~ /^Crate:/)    { crate = $i;    sub(/^Crate:[ \t]*/, "", crate) }
                if ($i ~ /^ID:/)       { id = $i;       sub(/^ID:[ \t]*/, "", id) }
                if ($i ~ /^Severity:/) { severity = $i; sub(/^Severity:[ \t]*/, "", severity) }
                if ($i ~ /^Solution:/) { solution = $i; sub(/^Solution:[ \t]*/, "", solution) }
            }
            if (id == "") next
            line = "- **" id "** in `" crate "`"
            if (severity != "") line = line ", severity " severity
            if (solution != "") line = line ". " solution
            print line
        }
    ')"
    if [ -n "$out" ]; then
        printf '%s\n' "$out"
    else
        echo "The audit failed with no vulnerability block in its output; read the full log."
    fi
}

open_number() {
    gh issue list --label "$label" --state open --json number --jq '.[0].number // empty'
}

open_issue() {
    local body="$1"
    [ -f "$body" ] || die "no such body file: $body"
    # The label has to exist before it can be filtered on; creating it is
    # idempotent, and fails harmlessly when it is already there.
    gh label create "$label" \
        --description "Opened when a cargo-audit run finds a live advisory against main" \
        --color B60205 > /dev/null 2>&1 || true

    local existing
    existing="$(open_number)"
    if [ -n "$existing" ]; then
        # The title is set again so that an issue filed under an older title
        # carries the one this script files under.
        gh issue edit "$existing" --title "$title" > /dev/null
        gh issue comment "$existing" --body-file "$body"
        echo "security-audit-issue: commented on the open issue #$existing."
    else
        gh issue create --title "$title" --label "$label" --body-file "$body"
    fi
}

close_issue() {
    local message="$1"
    local existing
    existing="$(open_number 2> /dev/null || true)"
    if [ -n "$existing" ]; then
        gh issue close "$existing" --comment "$message"
        echo "security-audit-issue: closed #$existing."
    else
        echo "security-audit-issue: no advisory issue open."
    fi
}

[ $# -eq 2 ] || die "usage: $0 findings LOG | open BODY_FILE | close MESSAGE"
case "$1" in
    findings) findings "$2" ;;
    open) open_issue "$2" ;;
    close) close_issue "$2" ;;
    *) die "unknown command: $1" ;;
esac
