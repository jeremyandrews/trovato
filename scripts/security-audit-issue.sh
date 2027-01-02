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
# at a time, found by its label rather than by guessing at a title. The two
# workflows can race, each find none open and each file one; the run that sees
# two keeps the oldest and closes the rest as duplicates, and `close` closes
# every one.
#
#   scripts/security-audit-issue.sh findings LOG    # what a failed cargo-audit log reports, as Markdown
#   scripts/security-audit-issue.sh unreadable LOG  # exits 0, saying which pin to move, if cargo-audit could not read the database
#   scripts/security-audit-issue.sh open BODY_FILE  # open the issue, or comment on the open one
#   scripts/security-audit-issue.sh close MESSAGE   # close every open one; a failed lookup fails
#
# `open` and `close` call `gh`, which reads its token from GH_TOKEN and the
# repository from GH_REPO or the checkout it runs in. Tested by
# scripts/ci-scripts-test.sh.
set -euo pipefail

title="Security audit: live advisories on main"
label="security-audit"

# The most advisories the summary names, and the longest line it gives one. The
# summary goes into an issue or pull request body, which GitHub caps at 65536
# characters, alongside at most 40000 bytes of the log; 50 lines of at most 300
# characters leave room for both and the prose around them.
max_findings=50
max_line=300

die() {
    echo "security-audit-issue: $*" >&2
    exit 1
}

# What a failed cargo-audit log says, as Markdown: the vulnerabilities it reports,
# one bullet each, or, when it reports none, that the audit failed without a
# finding. A database that could not be fetched or checked out, a pin past its
# age limit, or a cargo-audit error is a broken audit, not a vulnerable
# dependency, and is not reported as one.
findings() {
    local log="$1"
    [ -f "$log" ] || die "no such log: $log"
    # Parse a copy with ANSI escapes removed, whatever the caller passed. Whether
    # cargo colourises depends on CARGO_TERM_COLOR, a cargo config, or a future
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
    local out count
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
    if [ -z "$out" ]; then
        echo "**The audit failed without reporting a vulnerability.** It did not run to"
        echo "a verdict: the advisory database could not be fetched or checked out, the"
        echo "pin is past its age limit, or cargo-audit itself failed. That is a broken"
        echo "audit, not a vulnerable dependency; the audit output says which."
        return
    fi
    count="$(printf '%s\n' "$out" | wc -l | tr -d ' ')"
    echo "**The audit reports $count vulnerable dependency finding(s) on \`main\`:**"
    echo
    # Not `head`: it leaves before the list is written, which `pipefail` makes an
    # error of (a broken pipe) whenever the list is long or the writer slow.
    printf '%s\n' "$out" | sed -n "1,${max_findings}p" | cut -c "1-$max_line"
    if [ "$count" -gt "$max_findings" ]; then
        echo "- and $((count - max_findings)) more; the audit output lists them all."
    fi
}

# Whether cargo-audit could not read the advisory database it was given, as when
# an advisory uses a format newer than it knows. For the pin bump alone, whose
# cargo-audit is as old as its pinned installer: exits 0 and says to move that
# pin, or 1, saying nothing, when the log shows no such failure.
unreadable() {
    local log="$1"
    [ -f "$log" ] || { echo "security-audit-issue: no such log: $log" >&2; exit 2; }
    grep -q "error loading advisory database" "$log" || return 1
    echo "**The installed cargo-audit cannot read the advisory database, so nothing was audited.**"
    echo "Its version is fixed by the pinned \`taiki-e/install-action\` commit in"
    echo "\`.github/workflows/advisory-pin-bump.yml\`: move that pin to a newer release"
    echo "(\`docs/RELEASING.md\`, \"Moving an action's pin\")."
}

# The open advisory issues, oldest first, one number a line.
open_numbers() {
    gh issue list --label "$label" --state open --limit 100 --json number \
        --jq '[.[].number] | sort | .[]'
}

open_issue() {
    local body="$1"
    [ -f "$body" ] || die "no such body file: $body"
    # The label has to exist before it can be filtered on; creating it is
    # idempotent, and fails harmlessly when it is already there. A real failure
    # (no access) fails the lookup below instead.
    gh label create "$label" \
        --description "Opened when a cargo-audit run finds a live advisory against main" \
        --color B60205 > /dev/null 2>&1 || true

    local numbers existing
    numbers="$(open_numbers)"
    existing="$(printf '%s\n' "$numbers" | sed -n 1p)"
    if [ -z "$existing" ]; then
        gh issue create --title "$title" --label "$label" --body-file "$body"
        # Another run may have filed one at the same moment. Then the oldest
        # stays, and if what was just filed is not it, its body goes to the
        # oldest and it is closed with the other duplicates below.
        numbers="$(open_numbers)"
        existing="$(printf '%s\n' "$numbers" | sed -n 1p)"
        [ -n "$existing" ] || die "filed the issue, then found none open"
        [ "$(printf '%s\n' "$numbers" | wc -l | tr -d ' ')" -gt 1 ] || return 0
        gh issue comment "$existing" --body-file "$body"
    else
        # The title is set again so that an issue filed under an older title
        # carries the one this script files under.
        gh issue edit "$existing" --title "$title" > /dev/null
        gh issue comment "$existing" --body-file "$body"
        echo "security-audit-issue: commented on the open issue #$existing."
    fi
    local n
    for n in $(printf '%s\n' "$numbers" | sed 1d); do
        gh issue close "$n" --reason "not planned" --comment "Duplicate of #$existing."
        echo "security-audit-issue: closed #$n, a duplicate of #$existing."
    done
}

close_issue() {
    local message="$1"
    # No `|| true` on the lookup: a failure there fails the run, so "no advisory
    # issue open" means exactly that and never that the question went unanswered.
    local numbers n
    numbers="$(open_numbers)"
    if [ -z "$numbers" ]; then
        echo "security-audit-issue: no advisory issue open."
        return
    fi
    for n in $numbers; do
        gh issue close "$n" --comment "$message"
        echo "security-audit-issue: closed #$n."
    done
}

[ $# -eq 2 ] || die "usage: $0 findings LOG | unreadable LOG | open BODY_FILE | close MESSAGE"
case "$1" in
    findings) findings "$2" ;;
    unreadable) unreadable "$2" ;;
    open) open_issue "$2" ;;
    close) close_issue "$2" ;;
    *) die "unknown command: $1" ;;
esac
