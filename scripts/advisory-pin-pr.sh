#!/usr/bin/env bash
#
# The pull request that moves .cargo/advisory-db-pin, for
# .github/workflows/advisory-pin-bump.yml, which says why it exists.
#
#   scripts/advisory-pin-pr.sh close-stale HEAD_SHA
#       `main` already pins HEAD_SHA: close a bump pull request still open.
#   scripts/advisory-pin-pr.sh publish HEAD_SHA STATUS
#       Run in a checkout of `main` whose pin scripts/advisory-pin-set.sh has
#       just moved to HEAD_SHA, after scripts/security-audit.sh exited STATUS
#       against it. Commits the pin, pushes it to $BUMP_BRANCH and opens the one
#       pull request or updates the open one. With STATUS 0, the pull request
#       is set to merge itself (squash); otherwise auto merge is turned off first
#       and it stays open, red, with the audit output in its body, read from
#       findings.md and audit-plain.log in the working directory.
#
# Only a pull request from this repository's own $BUMP_BRANCH is ever touched,
# never one from a fork whose branch has the same name, and it is set to merge
# only at the commit this run audited: the merge request names that commit, and
# GitHub refuses it if the head has moved by then. The branch is writable only by
# the app and the repository's maintainers.
#
# Environment: BUMP_BRANCH, ADVISORY_DB_URL, RUN_URL, APP_SLUG (whose bot user
# commits), GH_TOKEN and GH_REPO for `gh`. Writes `number=N` to GITHUB_OUTPUT
# when set. Tested by scripts/ci-scripts-test.sh, with a stand-in `gh`.
set -euo pipefail

die() {
    echo "advisory-pin-pr: $*" >&2
    exit 1
}

: "${BUMP_BRANCH:?}" "${ADVISORY_DB_URL:?}" "${RUN_URL:?}"

# The open bump pull request from this repository's branch, if there is one.
# `--head` matches the branch name alone, which a fork can copy.
bump_pr() {
    gh pr list --head "$BUMP_BRANCH" --base main --state open \
        --json number,isCrossRepository \
        --jq '[.[] | select(.isCrossRepository == false)][0].number // empty'
}

close_stale() {
    local head="$1" stale
    stale="$(bump_pr)"
    [ -n "$stale" ] || return 0
    # It would now only move the pin back.
    gh pr close "$stale" --delete-branch --comment \
        "\`main\` already pins the advisory database head \`$head\`. Closing."
}

publish() {
    local head="$1" status="$2"
    [[ "$head" =~ ^[0-9a-f]{40}$ ]] || die "not a commit id: '$head'"
    : "${APP_SLUG:?}"
    local today short title existing
    today="$(date -u +%F)"
    short="${head:0:12}"
    title="Advisory database pin to $short ($today)"
    existing="$(bump_pr)"

    # Off before anything is pushed, and confirmed off: a pull request whose
    # auto merge an earlier, passing day enabled must never merge a pin that
    # fails today, and the required checks alone would not stop it. A failure
    # here stops the run before the push.
    if [ "$status" != 0 ] && [ -n "$existing" ]; then
        if [ "$(auto_merge "$existing")" = true ]; then
            gh pr merge "$existing" --disable-auto
            [ "$(auto_merge "$existing")" = false ] ||
                die "auto merge is still enabled on #$existing; not pushing a failing pin to it"
            echo "Auto merge disabled on #$existing."
        fi
    fi

    # The commit is the app's, so it is attributed to the app's bot user.
    local bot_id
    bot_id="$(gh api "/users/${APP_SLUG}%5Bbot%5D" --jq .id)"
    git config user.name "${APP_SLUG}[bot]"
    git config user.email "${bot_id}+${APP_SLUG}[bot]@users.noreply.github.com"

    # The branch is rebuilt from `main` every day, so the pull request is always
    # one commit on the current `main`.
    local main_sha
    main_sha="$(git rev-parse HEAD)"
    git checkout -q -B "$BUMP_BRANCH"
    git add .cargo/advisory-db-pin
    git commit -q -m "$title" -m "Moves .cargo/advisory-db-pin to the head of $ADVISORY_DB_URL on $today. Run: $RUN_URL"

    # Pushed only when the branch is not already exactly this change: one commit
    # on the current `main` with the same tree, so a pull request whose checks
    # are running is not restarted for nothing. Anything else on the branch,
    # another pin, an older `main` or a commit with more in it, is replaced. The
    # lease refuses the push if the branch moved since it was read.
    local merge_sha remote_sha=""
    merge_sha="$(git rev-parse HEAD)"
    if git fetch --quiet --depth 2 origin "+refs/heads/$BUMP_BRANCH:refs/remotes/origin/$BUMP_BRANCH" 2> /dev/null; then
        remote_sha="$(git rev-parse "refs/remotes/origin/$BUMP_BRANCH")"
    fi
    if [ -n "$remote_sha" ] &&
        [ "$(git rev-list --parents -n 1 "$remote_sha" | cut -d' ' -f2-)" = "$main_sha" ] &&
        [ "$(git rev-parse "$remote_sha^{tree}")" = "$(git rev-parse "HEAD^{tree}")" ]; then
        merge_sha="$remote_sha"
        echo "The branch already carries exactly this change on the current main; not pushing."
    else
        git push --force-with-lease="refs/heads/$BUMP_BRANCH:$remote_sha" origin "HEAD:refs/heads/$BUMP_BRANCH"
    fi

    write_body "$head" "$today" "$status" > pr-body.md

    local number
    if [ -n "$existing" ]; then
        gh pr edit "$existing" --title "$title" --body-file pr-body.md
        number="$existing"
        echo "Updated pull request #$number."
    else
        local url
        url="$(gh pr create --base main --head "$BUMP_BRANCH" \
            --title "$title" --body-file pr-body.md)"
        number="${url##*/}"
        echo "Opened pull request $url."
    fi
    [[ "$number" =~ ^[0-9]+$ ]] || die "no pull request number: '$number'"
    if [ -n "${GITHUB_OUTPUT:-}" ]; then
        echo "number=$number" >> "$GITHUB_OUTPUT"
    fi

    if [ "$status" = 0 ]; then
        # No --delete-branch: the one branch is rebuilt and force-pushed every
        # day, so a merged one left behind costs nothing.
        # GitHub refuses to enable auto merge on a pull request that is already
        # mergeable (its checks green, nothing pushed today), so that one is
        # merged now. Either way only at the audited commit, and branch
        # protection still decides: the app cannot bypass it.
        gh pr merge "$number" --auto --squash --match-head-commit "$merge_sha" ||
            gh pr merge "$number" --squash --match-head-commit "$merge_sha"
        echo "Auto merge (squash) enabled on #$number at $merge_sha."
    fi
}

# true or false: whether auto merge is enabled on pull request $1.
auto_merge() {
    gh pr view "$1" --json autoMergeRequest --jq '.autoMergeRequest != null'
}

write_body() {
    local head="$1" today="$2" status="$3"
    echo "Moves \`.cargo/advisory-db-pin\` to \`$head\`, the head of the"
    echo "RustSec advisory database on $today, so pull requests audit against"
    echo "every advisory published up to today. Opened by"
    echo "\`.github/workflows/advisory-pin-bump.yml\`; run: $RUN_URL"
    echo
    if [ "$status" = 0 ]; then
        echo "The pinned audit passes at the new head. Auto merge is on: this"
        echo "merges itself once its required checks are green."
        return
    fi
    echo "**The pinned audit fails at the new head, so this does not merge.**"
    echo
    cat findings.md
    echo
    echo "A vulnerable dependency is fixed by upgrading it in its own pull request;"
    echo "the next day's run then passes and merges this. Never merge this past a"
    echo "finding: the pin is what every pull request audits against, so it would"
    echo "turn every open branch red for an advisory none of them caused. See"
    echo "\`docs/security-audit.md\`."
    echo
    echo "<details><summary>Audit output</summary>"
    echo
    echo '```'
    # A pull request body is capped at 65536 characters; findings.md is bounded
    # by scripts/security-audit-issue.sh to leave room for this.
    tail -c 40000 audit-plain.log
    echo '```'
    echo
    echo "</details>"
}

case "${1:-}" in
    close-stale)
        [ $# -eq 2 ] || die "usage: $0 close-stale HEAD_SHA"
        close_stale "$2"
        ;;
    publish)
        [ $# -eq 3 ] || die "usage: $0 publish HEAD_SHA STATUS"
        publish "$2" "$3"
        ;;
    *) die "usage: $0 close-stale HEAD_SHA | publish HEAD_SHA STATUS" ;;
esac
