# shellcheck shell=sh
#
# The download retry of the infrastructure checks (B575at) and the Lean job,
# sourced by scripts/ci-infra-check.sh, the deploy/aws test scripts it runs,
# the script it runs in the tflint container (/bin/sh there, so this is POSIX
# sh, and bash 3.2 safe), and .github/workflows/lean.yml.
#
#   retry <what> <command> [<arg> ...]
#
# Runs the command up to three times in all, pausing RETRY_PAUSE seconds
# (default 2) after the first failure and twice that after the second. Each
# failed attempt is named on stderr with its exit code, after whatever the
# command itself printed, and the last failure's exit code is returned.
#
# For downloads only (tofu init, tflint --init, docker pull, a toolchain): a
# check that fails is a real failure the first time, and is never wrapped in
# this.
# POSIX sh has no `local`, so the function's variables are named retry_*.

retry() {
    retry_what="$1"
    retry_attempt=1
    shift
    while :; do
        retry_status=0
        "$@" || retry_status=$?
        [ "$retry_status" -eq 0 ] && return 0
        echo "retry: $retry_what: attempt $retry_attempt of 3 failed (exit $retry_status)" >&2
        if [ "$retry_attempt" -ge 3 ]; then
            echo "retry: $retry_what: giving up" >&2
            return "$retry_status"
        fi
        sleep $(( ${RETRY_PAUSE:-2} * retry_attempt ))
        retry_attempt=$((retry_attempt + 1))
    done
}
