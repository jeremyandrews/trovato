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
# once stay inside the token's 1,000 calls an hour. An artifact counted or
# listed before it is finished, and a call that fails (a 5xx, a rate limit),
# are asked again on the next poll. Exits 1 when Build tests ends without
# success, when the artifact is past its expires_at, when Build tests has
# succeeded and its artifact is still not listed a check later (an expired
# one is removed from the list), or in --sha mode when no CI run of the
# commit appears in 10 minutes. Writes `run_id=<id>` to $GITHUB_OUTPUT.
# Needs gh, GH_TOKEN and GITHUB_REPOSITORY.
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
# The artifact's state, from the listing of the run's artifacts:
#   ready    listed, not expired: downloadable
#   expired  past its expires_at (it is kept a day)
#   pending  counted or listed but not finished: the moment Build tests'
#            upload finalizes it, the count and the list disagree for a
#            second or two (B575y, docs/design/ci-flakes-2026-12/b575y-cause.md)
#   none     not there yet
# A failed call reads as "unanswered" and is asked again on the next poll.
# shellcheck disable=SC2016 # jq's own $a, not the shell's
state_jq='def past: (.expires_at // "") as $e | $e != "" and ($e | sub("\\.[0-9]+"; "") | fromdateiso8601) < now;
  [.artifacts[]? | select(.name == "prebuilt-tests")] as $a
  |   if any($a[]; .expired == false and (past | not)) then "ready"
  elif any($a[]; past) then "expired"
  elif (.total_count // 0) > 0 then "pending"
  else "none" end'
n=0
built=""
while :; do
  state=$(gh api "$api/artifacts?name=prebuilt-tests" --jq "$state_jq") || state=unanswered
  [ "$state" = ready ] && break
  if [ "$state" = expired ]; then
    echo "::error::Build tests' prebuilt-tests artifact of run $run has expired (it is kept a day); re-run all of that run's jobs, not only the failed ones, to build it again"
    exit 1
  fi
  case "$state" in
    (pending) echo "the prebuilt-tests artifact of run $run is listed but not finished yet; asking again" ;;
    (unanswered) echo "the artifact list of run $run did not answer; asking again" ;;
  esac
  n=$((n + 1))
  if [ $((n % 3)) = 0 ]; then
    a=${attempt:-$(gh api "$api" --jq '.run_attempt' || true)}
    c=""
    if [ -n "$a" ]; then
      c=$(gh api "$api/attempts/$a/jobs?per_page=100" --jq '.jobs[] | select(.name == "Build tests") | .conclusion // ""') ||
        { c=""; echo "the job list of run $run did not answer; asking again"; }
    fi
    if [ -n "$c" ] && [ "$c" != success ]; then
      echo "::error::Build tests ended $c in run $run, so there are no tests to run"
      exit 1
    fi
    # Build tests succeeded and, a whole check later, its artifact is still not
    # listed: it has expired and been removed (it is kept a day), or was
    # deleted. The listing shows a finished upload within a second or two.
    if [ "$c" = success ] && [ "$state" = none ]; then
      if [ -n "$built" ]; then
        echo "::error::Build tests succeeded in run $run but its prebuilt-tests artifact is not listed a minute later: it is kept a day, then removed; re-run all of that run's jobs, not only the failed ones, to build it again"
        exit 1
      fi
      built=1
    fi
  fi
  sleep 20
done
echo "found the prebuilt-tests artifact of run $run"
echo "waited $(($(date +%s) - start)) s for Build tests"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "run_id=$run" >> "$GITHUB_OUTPUT"
fi
