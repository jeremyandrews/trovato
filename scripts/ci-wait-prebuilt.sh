#!/usr/bin/env bash
# Wait for Build tests' `prebuilt-tests` artifact of a CI run, as a Test shard
# and the Flake gate do before they run anything (docs/testing-ci.md).
#
#   ci-wait-prebuilt.sh RUN_ID ATTEMPT   that run's artifact, Build tests of that attempt
#   ci-wait-prebuilt.sh --sha SHA EVENT  the newest ci.yml run of commit SHA for EVENT
#                                        (the Flake gate's own workflow), its latest attempt
#
# Polls the run's artifacts every 20 s and Build tests' conclusion every
# third poll: about 30 calls for a build of eight minutes, so several runs at
# once stay inside the token's 1,000 calls an hour. Exits 1 when Build tests
# ends without success, when the artifact has expired (it is kept a day), or
# in --sha mode when no CI run of the commit appears in 10 minutes. Writes
# `run_id=<id>` to $GITHUB_OUTPUT. Needs gh, GH_TOKEN and GITHUB_REPOSITORY.
set -euo pipefail

repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be set}
start=$(date +%s)
if [ "${1:-}" = --sha ]; then
  sha=${2:?usage: ci-wait-prebuilt.sh --sha SHA EVENT}
  event=${3:?usage: ci-wait-prebuilt.sh --sha SHA EVENT}
  # The CI run starts from the same push; it may take a moment to appear.
  n=0
  while :; do
    run=$(gh api "repos/$repo/actions/workflows/ci.yml/runs?head_sha=$sha&event=$event&per_page=1" \
      --jq '.workflow_runs[0].id // ""' 2> /dev/null || true)
    [ -n "$run" ] && break
    n=$((n + 1))
    if [ "$n" -ge 30 ]; then
      echo "::error::no CI run (ci.yml) of $sha for $event after 10 minutes, so there are no prebuilt tests; start one (gh workflow run ci.yml --ref <branch> -f runs=0) and re-run this job"
      exit 1
    fi
    sleep 20
  done
  attempt=""
  echo "the CI run of $sha: https://github.com/$repo/actions/runs/$run"
else
  run=${1:?usage: ci-wait-prebuilt.sh RUN_ID ATTEMPT}
  attempt=${2:?usage: ci-wait-prebuilt.sh RUN_ID ATTEMPT}
fi

api="repos/$repo/actions/runs/$run"
n=0
while :; do
  state=$(gh api "$api/artifacts?name=prebuilt-tests" --jq 'if any(.artifacts[]; .expired | not) then "ready" elif .total_count > 0 then "expired" else "none" end')
  [ "$state" = ready ] && break
  if [ "$state" = expired ]; then
    echo "::error::Build tests' prebuilt-tests artifact of run $run has expired (it is kept a day); re-run all of that run's jobs, not only the failed ones, to build it again"
    exit 1
  fi
  n=$((n + 1))
  if [ $((n % 3)) = 0 ]; then
    a=${attempt:-$(gh api "$api" --jq '.run_attempt')}
    c=$(gh api "$api/attempts/$a/jobs?per_page=100" --jq '.jobs[] | select(.name == "Build tests") | .conclusion // ""')
    if [ -n "$c" ] && [ "$c" != success ]; then
      echo "::error::Build tests ended $c in run $run, so there are no tests to run"
      exit 1
    fi
  fi
  sleep 20
done
echo "waited $(($(date +%s) - start)) s for Build tests"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "run_id=$run" >> "$GITHUB_OUTPUT"
fi
