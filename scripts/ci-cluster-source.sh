#!/usr/bin/env bash
#
# Which image the Cluster job (ci.yml) tests, from the results of the jobs it
# waited for: `release`, the release Dockerfile's, or `prebuilt`, one assembled
# from the kernel and plugins this run built (scripts/ci-cluster-image.sh).
#
#   ci-cluster-source.sh EVENT CHANGES WANTED IMAGE KERNEL TESTS
#
# EVENT is the workflow's event. CHANGES is the result of the job that decides
# which checks run and WANTED its `release_image` answer. IMAGE, KERNEL and
# TESTS are the results of the jobs that build the release image, the kernel
# and the cluster tests. Prints the choice, and writes `source=<choice>` to
# $GITHUB_OUTPUT when set.
#
# `prebuilt` needs all of it said: a pull request, whose `changes` job
# succeeded and answered `false`, and an image job skipped for that. Anything
# else is an error, naming the job that built nothing: the Cluster job runs
# whatever the others ended as, since a skipped job counts as passed, so it is
# this that fails it, at once.
set -euo pipefail

if [ "$#" -ne 6 ]; then
  echo "usage: $0 EVENT CHANGES WANTED IMAGE KERNEL TESTS" >&2
  exit 2
fi
event=$1 changes=$2 wanted=$3 release=$4 kernel=$5 tests=$6

stop() { echo "::error::$1, so the Cluster job has nothing to test"; exit 1; }

[ "$tests" = success ] || stop "Build tests, which builds the cluster tests, ended ${tests:-with no result}"
case "$release" in
  success) choice=release ;;
  skipped)
    if [ "$event" != pull_request ] || [ "$changes" != success ] || [ "$wanted" != false ]; then
      stop "the release image was not built, and only a pull request whose changed files were read and need none may go without (event $event, changes ${changes:-none}, release_image '$wanted')"
    fi
    [ "$kernel" = success ] || stop "Accessibility kernel, which builds the kernel, ended ${kernel:-with no result}"
    choice=prebuilt ;;
  *) stop "Cluster image, which builds the release image, ended ${release:-with no result}" ;;
esac
echo "the image to test: $choice"
if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "source=$choice" >> "$GITHUB_OUTPUT"; fi
