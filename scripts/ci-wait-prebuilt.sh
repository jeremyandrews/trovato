#!/usr/bin/env bash
# Wait for Build tests' `prebuilt-tests` artifact of a CI run, as a Test shard
# and the Flake gate do before they run anything (docs/testing-ci.md), or for
# another job's artifact of test binaries.
#
#   ci-wait-prebuilt.sh RUN_ID ATTEMPT   that run's artifact, Build tests of that attempt
#                                        (ATTEMPT empty: the run's latest)
#   ci-wait-prebuilt.sh --sha SHA EVENT  the newest ci.yml run of commit SHA for EVENT
#                                        (the Flake gate's own workflow), its latest attempt;
#                                        EVENT may be a comma-separated list, asked in order
#                                        on each poll (`push,workflow_dispatch` on `main`,
#                                        whose push run a Markdown-only commit skips); a
#                                        cancelled run gives way to a later event's
#
# Options, before either form:
#   --artifact NAME   wait for NAME rather than prebuilt-tests
#   --job JOB         the ci.yml job (its `name:`) that uploads it, rather than
#                     Build tests
#   --or-build        the Flake gate's wait for the binaries other jobs built
#                     (the unit tests, cluster_test, the Pagefind harness): an
#                     artifact it cannot have is not an error, since the gate
#                     then builds those binaries itself, as it did before they
#                     were handed over. Expired, or JOB absent from the run,
#                     or JOB ended (in any conclusion: the job uploads before
#                     it tests) with the artifact still not listed three polls
#                     later, prints a line saying the gate builds them, writes
#                     `found=0` and exits 0; found, it writes `found=1`.
#
# Polls the run's artifacts every 20 s and Build tests' conclusion every third
# poll: about 30 calls for a build of eight minutes. A Test shard (ATTEMPT
# given) polls every 60 s from the 61st poll, after 20 minutes: 160 calls for a
# wait of 79, where six shards at 20 s would make 1,440 an hour and the token
# has 1,000. The Flake gate keeps to 20 s, since the time it takes to notice the
# artifact comes off what it may spend on tests. An artifact counted or
# listed but not shown finished, and a call that fails (a 5xx, a rate limit),
# are asked again on the next poll. Exits 1 when Build tests ends without
# success, when the artifact is past its expires_at, when the step's timeout
# stops the wait (saying what it last saw; an artifact past its day is removed
# from the list), or in --sha mode when no CI run of the commit appears in 10
# minutes. Writes `run_id=<id>` to $GITHUB_OUTPUT. Needs gh, GH_TOKEN and
# GITHUB_REPOSITORY.
#
# Exits 3, --or-build too, when another workflow's run (ATTEMPT empty) was
# cancelled, whether or not the artifact is there: the gate ends rather than
# hold its runner for a run nobody waits for (B575ar). The run itself is asked,
# every third poll and before the wait ends, since a run cancelled before its
# jobs were created lists no jobs, and one cancelled after Build tests lists
# that job as a success. On `main` that is no accident: a push's run that is
# waiting when a newer commit is pushed is dropped, which GitHub reports as
# cancelled, with no jobs (ci.yml's `concurrency`, B575bv). The message then
# says so, and that CI dispatched on the commit gives it a run. One cancelled
# after its jobs were made gets no such words: a test may have failed in it.
set -euo pipefail

repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be set}
start=$(date +%s)
artifact=prebuilt-tests
job="Build tests"
or_build=""
while :; do
  case "${1:-}" in
    (--artifact) artifact=${2:?--artifact needs a name}; shift 2 ;;
    (--job) job=${2:?--job needs a name}; shift 2 ;;
    (--or-build) or_build=1; shift ;;
    (*) break ;;
  esac
done
# Both go inside jq strings below.
case "$artifact$job" in
  (*\"* | *\\*) echo "::error::an artifact or job name with a quote or backslash: $artifact, $job"; exit 2 ;;
esac
out() {
  if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "$1" >> "$GITHUB_OUTPUT"; fi
}
# Exits 3 when the run was cancelled, and sets run_attempt otherwise. Only
# another workflow's run is asked: a run's own jobs are cancelled with it. A
# call that fails is asked again, up to $1 times in all; unanswered,
# run_attempt is empty.
stop_if_cancelled() {
  run_attempt=$attempt
  [ -z "$attempt" ] || return 0
  local try=1
  until run_attempt=$(gh api "$api" --jq 'if .conclusion == "cancelled" then "cancelled" else .run_attempt end'); do
    run_attempt=""
    [ "$try" -lt "$1" ] || return 0
    try=$((try + 1))
    sleep 20 &
    wait $!
  done
  if [ "$run_attempt" = cancelled ]; then
    if [ -n "$pushed" ] && [ "$(gh api "$api/jobs?per_page=1" --jq '.total_count' || true)" = 0 ]; then
      echo "::error::CI run $run was cancelled, so nothing is run from its $artifact artifact. No test ran, so none failed: on main, a run that is waiting when a newer commit is pushed is dropped. For this commit's own run, dispatch CI on it (gh workflow run ci.yml --ref <a branch or tag at this commit> -f runs=0), then re-run this job"
    else
      echo "::error::CI run $run was cancelled, so nothing is run from its $artifact artifact; re-run all of that run's jobs, then this job"
    fi
    exit 3
  fi
}
# Set when the run found is a push's: on `main`, one GitHub may have dropped.
pushed=""
# --or-build: the gate builds these binaries itself; say why, and stop.
build_instead() {
  stop_if_cancelled "${asks:-3}"
  echo "::notice::no $artifact from run $run ($1), so the flake gate builds those test binaries itself"
  out found=0
  exit 0
}
if [ "${1:-}" = --sha ]; then
  sha=${2:?usage: ci-wait-prebuilt.sh --sha SHA EVENT}
  event=${3:?usage: ci-wait-prebuilt.sh --sha SHA EVENT}
  # The CI run starts from the same push; it may take a moment to appear.
  n=0
  while :; do
    run=""
    for e in ${event//,/ }; do
      found=$(gh api "repos/$repo/actions/workflows/ci.yml/runs?head_sha=$sha&event=$e&per_page=1" \
        --jq '.workflow_runs[0] // empty | "\(.id) \(.conclusion // "")"' 2> /dev/null || true)
      [ -n "$found" ] || continue
      # The first run found, unless it was cancelled and a later event's was not.
      if [ -z "$run" ] || [ "${found#* }" != cancelled ]; then
        run=${found%% *}
        conclusion=${found#* }
        if [ "$e" = push ]; then pushed=1; else pushed=""; fi
      fi
      if [ "${found#* }" != cancelled ]; then break; fi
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
  api="repos/$repo/actions/runs/$run"
  echo "the CI run of $sha: https://github.com/$repo/actions/runs/$run"
  if [ "$conclusion" = cancelled ]; then stop_if_cancelled 3; fi
else
  run=${1:?usage: ci-wait-prebuilt.sh RUN_ID ATTEMPT}
  attempt=${2?usage: ci-wait-prebuilt.sh RUN_ID ATTEMPT}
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
  [.artifacts[]? | select(.name == "'"$artifact"'")] as $a
  |   if any($a[]; .id != null and .expired == false and (expiry as $e | $e != null and $e >= now)) then "ready"
  elif any($a[]; expiry as $e | $e != null and $e < now) then "expired"
  elif (.total_count // 0) > 0 or ($a | length) > 0 then "pending"
  else "none" end'
# The job's conclusion: empty while it runs, `absent` when the run has no
# such job.
# shellcheck disable=SC2016 # jq's own $j
job_jq='[.jobs[] | select(.name == "'"$job"'")] as $j | if ($j | length) == 0 then "absent" else ($j[0].conclusion // "") end'
state=none
c=""
ended_polls=0
# The step's own timeout ends the wait with a signal; say what it was
# waiting for. A Build tests that succeeded with its artifact never listed
# means the artifact was removed: it is kept a day.
stopped() {
  if [ -n "$or_build" ]; then
    asks=1 # the step is being killed: no time to ask twice
    build_instead "the wait reached the step's timeout; the last listing read $state and $job was ${c:-not finished}"
  fi
  if [ "$c" = success ] && [ "$state" = none ]; then
    echo "::error::the wait for run $run's $artifact artifact reached the step's timeout: $job succeeded but the artifact is not listed, so it has been removed (it is kept a day); re-run all of that run's jobs, not only the failed ones, to build it again"
  else
    echo "::error::the wait for run $run's $artifact artifact reached the step's timeout; the last listing read $state and $job was ${c:-not finished}"
  fi
  exit 1
}
trap stopped INT TERM
n=0
told=""
while :; do
  state=$(gh api "$api/artifacts?name=$artifact" --jq "$state_jq") || state=unanswered
  if [ "$state" = ready ]; then
    stop_if_cancelled 3
    break
  fi
  if [ "$state" = expired ]; then
    if [ -n "$or_build" ]; then build_instead "it has expired: it is kept a day"; fi
    echo "::error::$job' $artifact artifact of run $run has expired (it is kept a day); re-run all of that run's jobs, not only the failed ones, to build it again"
    exit 1
  fi
  case "$state" in
    (pending) echo "the $artifact artifact of run $run is listed but not finished yet; asking again" ;;
    (unanswered) echo "the artifact list of run $run did not answer; asking again" ;;
  esac
  # --or-build: the job ended and the artifact is still not listed three
  # polls later (the listing can lag the upload by a poll, B575y).
  if [ -n "$or_build" ] && [ -n "$c" ] && [ "$state" = none ]; then
    ended_polls=$((ended_polls + 1))
    if [ "$ended_polls" -ge 3 ]; then build_instead "$job ended $c without it"; fi
  fi
  n=$((n + 1))
  if [ $((n % 3)) = 0 ]; then stop_if_cancelled 1; fi
  if [ $((n % 3)) = 0 ] && [ -z "$c" ]; then
    if [ -n "$run_attempt" ]; then
      c=$(gh api "$api/attempts/$run_attempt/jobs?per_page=100" --jq "$job_jq") ||
        { c=""; echo "the job list of run $run did not answer; asking again"; }
    fi
    if [ "$c" = absent ]; then
      if [ -n "$or_build" ]; then build_instead "run $run has no job $job"; fi
      c=""
    fi
    if [ -z "$or_build" ] && [ -n "$c" ] && [ "$c" != success ]; then
      echo "::error::$job ended $c in run $run, so there are no tests to run"
      exit 1
    fi
    if [ -z "$or_build" ] && [ "$c" = success ] && [ "$state" = none ] && [ -z "$told" ]; then
      echo "$job succeeded but its artifact is not listed yet; still asking (if this lasts, it has been removed after its day: re-run all of that run's jobs)"
      told=1
    fi
  fi
  # In the background, so the step's timeout signal ends the wait at once.
  if [ -n "$attempt" ] && [ "$n" -gt 60 ]; then sleep 60 & else sleep 20 & fi
  wait $!
done
trap - INT TERM

echo "found the $artifact artifact of run $run"
echo "waited $(($(date +%s) - start)) s for $job"
out "run_id=$run"
if [ -n "$or_build" ]; then out found=1; fi
