#!/usr/bin/env bash
# Wait for Build tests' `prebuilt-tests` artifact of a CI run, as a Test shard
# and the Flake gate do before they run anything (docs/testing-ci.md).
#
#   ci-wait-prebuilt.sh RUN_ID ATTEMPT   that run's artifact, Build tests of that attempt
#   ci-wait-prebuilt.sh --sha SHA EVENT  the newest ci.yml run of commit SHA for EVENT
#                                        (the Flake gate's own workflow), its latest attempt;
#                                        EVENT may be a comma-separated list, asked in order
#                                        on each poll (`push,workflow_dispatch` on `main`,
#                                        whose push run a Markdown-only commit skips)
#
# Polls the run's artifacts every 20 s and Build tests' conclusion every
# third poll: about 30 calls for a build of eight minutes, so several runs at
# once stay inside the token's 1,000 calls an hour. An artifact counted or
# listed but not shown finished, and a call that fails (a 5xx, a rate limit),
# are asked again on the next poll. Exits 1 when Build tests ends without
# success, when the artifact is past its expires_at, when the step's timeout
# stops the wait (saying what it last saw; an artifact past its day is removed
# from the list), or in --sha mode when no CI run of the commit appears in 10
# minutes. Writes `run_id=<id>` to $GITHUB_OUTPUT. Needs gh, GH_TOKEN and
# GITHUB_REPOSITORY.
set -euo pipefail

repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be set}
start=$(date +%s)
if [ "${1:-}" = --sha ]; then
  sha=${2:?usage: ci-wait-prebuilt.sh --sha SHA EVENT}
  event=${3:?usage: ci-wait-prebuilt.sh --sha SHA EVENT}
  # The CI run starts from the same push; it may take a moment to appear.
  n=0
  while :; do
    run=""
    for e in ${event//,/ }; do
      run=$(gh api "repos/$repo/actions/workflows/ci.yml/runs?head_sha=$sha&event=$e&per_page=1" \
        --jq '.workflow_runs[0].id // ""' 2> /dev/null || true)
      [ -n "$run" ] && break
    done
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
#   ready    listed with an id, not expired and an expires_at not yet past:
#            a finished upload, downloadable
#   expired  past its expires_at (it is kept a day)
#   pending  counted or listed but not shown finished: the moment Build
#            tests' upload finalizes it, the listing's count and its list can
#            disagree for a second or so (B575y,
#            docs/design/ci-flakes-2026-12/b575y-cause.md)
#   none     not there yet
# A failed call reads as "unanswered" and is asked again on the next poll.
# shellcheck disable=SC2016 # jq's own $a, not the shell's
state_jq='def expiry: (.expires_at // "") | if . == "" then null else (sub("\\.[0-9]+"; "") | fromdateiso8601) end;
  [.artifacts[]? | select(.name == "prebuilt-tests")] as $a
  |   if any($a[]; .id != null and .expired == false and (expiry as $e | $e != null and $e >= now)) then "ready"
  elif any($a[]; expiry as $e | $e != null and $e < now) then "expired"
  elif (.total_count // 0) > 0 or ($a | length) > 0 then "pending"
  else "none" end'
state=none
c=""
# The step's own timeout ends the wait with a signal; say what it was
# waiting for. A Build tests that succeeded with its artifact never listed
# means the artifact was removed: it is kept a day.
stopped() {
  if [ "$c" = success ] && [ "$state" = none ]; then
    echo "::error::the wait for run $run's prebuilt-tests artifact reached the step's timeout: Build tests succeeded but the artifact is not listed, so it has been removed (it is kept a day); re-run all of that run's jobs, not only the failed ones, to build it again"
  else
    echo "::error::the wait for run $run's prebuilt-tests artifact reached the step's timeout; the last listing read $state and Build tests was ${c:-not finished}"
  fi
  exit 1
}
trap stopped INT TERM
n=0
told=""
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
    if [ -n "$a" ]; then
      c=$(gh api "$api/attempts/$a/jobs?per_page=100" --jq '.jobs[] | select(.name == "Build tests") | .conclusion // ""') ||
        { c=""; echo "the job list of run $run did not answer; asking again"; }
    fi
    if [ -n "$c" ] && [ "$c" != success ]; then
      echo "::error::Build tests ended $c in run $run, so there are no tests to run"
      exit 1
    fi
    if [ "$c" = success ] && [ "$state" = none ] && [ -z "$told" ]; then
      echo "Build tests succeeded but its artifact is not listed yet; still asking (if this lasts, it has been removed after its day: re-run all of that run's jobs)"
      told=1
    fi
  fi
  # In the background, so the step's timeout signal ends the wait at once.
  sleep 20 &
  wait $!
done
trap - INT TERM

echo "found the prebuilt-tests artifact of run $run"
echo "waited $(($(date +%s) - start)) s for Build tests"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "run_id=$run" >> "$GITHUB_OUTPUT"
fi
