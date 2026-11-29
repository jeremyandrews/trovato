#!/usr/bin/env bash
#
# No static AWS key in any workflow (BG16, decision 6): CI reaches AWS through
# GitHub OIDC and short lived roles only. Fails on
#   - an AWS access key ID (AKIA or ASIA and 16 more characters),
#   - an action given `aws-access-key-id` or `aws-secret-access-key`,
#   - AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY or AWS_SESSION_TOKEN set in a
#     workflow at all, from a literal or from a repository secret: a key kept
#     in GitHub's secrets is still a static key.
# The CI MinIO's credentials are made at random per run by
# scripts/ci-start-minio.sh and written to $GITHUB_ENV, never into a workflow.
#
#   ./scripts/ci-check-no-static-aws-keys.sh [workflow directory]
set -euo pipefail

dir="${1:-$(cd "$(dirname "$0")/.." && pwd)/.github/workflows}"
status=0

report() {
    echo "$1"
    printf '%s\n' "$2" | sed 's/^/    /'
    status=1
}

if hits=$(grep -rnE '(AKIA|ASIA)[A-Z0-9]{16}' "$dir"); then
    report "an AWS access key ID is in a workflow:" "$hits"
fi
if hits=$(grep -rnE '^[^#]*aws-(access-key-id|secret-access-key)[[:space:]]*:' "$dir"); then
    report "a workflow passes a static key to an action (use role-to-assume with OIDC):" "$hits"
fi
if hits=$(grep -rnE '^[^#]*AWS_(ACCESS_KEY_ID|SECRET_ACCESS_KEY|SESSION_TOKEN)[[:space:]]*[:=]' "$dir"); then
    report "a workflow sets an AWS credential (use OIDC and role-to-assume):" "$hits"
fi

if [ "$status" = 0 ]; then
    echo "no static AWS key in $dir"
fi
exit "$status"
