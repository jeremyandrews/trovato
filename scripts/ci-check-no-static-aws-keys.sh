#!/usr/bin/env bash
#
# No static AWS key in any workflow or local action (BG16, decision 6): CI
# reaches AWS through GitHub OIDC and short lived roles only. Fails on
#   - an AWS access key ID (AKIA or ASIA and 16 more characters),
#   - an action given `aws-access-key-id` or `aws-secret-access-key`, quoted
#     or not,
#   - AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY or AWS_SESSION_TOKEN set at all,
#     quoted or not, from a literal or from a repository secret: a key kept in
#     GitHub's secrets is still a static key,
#   - `aws_access_key_id`, `aws_secret_access_key` or `aws_session_token`
#     anywhere (`aws configure set`, with or without a profile, or a
#     credentials file written by a step), in any case.
# The CI MinIO's credentials are made at random per run by
# scripts/ci-start-minio.sh and written to $GITHUB_ENV, never into a workflow.
#
#   ./scripts/ci-check-no-static-aws-keys.sh [directory ...]
#
# With no directory: .github/workflows and .github/actions.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
if [ "$#" = 0 ]; then
    set -- "$root/.github/workflows"
    if [ -d "$root/.github/actions" ]; then
        set -- "$@" "$root/.github/actions"
    fi
fi
status=0
# Every directory must be there and readable: grep's own failure (exit 2)
# must not read as "no hit".
for dir in "$@"; do
    [ -d "$dir" ] && [ -r "$dir" ] || { echo "cannot read $dir" >&2; exit 2; }
done

report() {
    echo "$1"
    printf '%s\n' "$2" | sed 's/^/    /'
    status=1
}

q="[\"']?"
# grep -rnE, without the lines that are only a comment: a `#` later on a line
# (a URL fragment, a shell comment after a command) hides nothing.
find_hits() {
    grep -rnE "$@" | grep -vE '^[^:]+:[0-9]+:[[:space:]]*#'
}
# A key ID is a leak even in a comment.
if hits=$(grep -rnE '(AKIA|ASIA)[A-Z0-9]{16}' "$@"); then
    report "an AWS access key ID is in a workflow:" "$hits"
fi
if hits=$(find_hits "${q}aws-(access-key-id|secret-access-key)${q}[[:space:]]*:" "$@"); then
    report "a workflow passes a static key to an action (use role-to-assume with OIDC):" "$hits"
fi
if hits=$(find_hits "${q}AWS_(ACCESS_KEY_ID|SECRET_ACCESS_KEY|SESSION_TOKEN)${q}[[:space:]]*[:=]" "$@"); then
    report "a workflow sets an AWS credential (use OIDC and role-to-assume):" "$hits"
fi
if hits=$(find_hits -i 'aws_(access_key_id|secret_access_key|session_token)' "$@"); then
    report "a workflow writes an AWS credential setting (aws configure, a credentials file; use OIDC and role-to-assume):" "$hits"
fi

if [ "$status" = 0 ]; then
    echo "no static AWS key in $*"
fi
exit "$status"
