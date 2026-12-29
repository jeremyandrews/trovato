#!/usr/bin/env bash
# Check a downloaded run against its own Test matrix. The weights come from
# runs of both passes alone: a shard of one pass (`passes.txt`,
# scripts/ci-time-budgets.sh) is refused, whatever else it holds.
set -eu
dir=$1
total=$2
[[ $total =~ ^[1-9][0-9]*$ ]] || exit 1
for ((i=1; i<=total; i++)); do
  shard=$dir/test-timings-shard-$i
  [ ! -e "$shard/passes.txt" ] || [ "$(cat "$shard/passes.txt")" = 2 ] || exit 1
  for pass in 1 2; do
    test -s "$shard/pass-$pass.txt" || exit 1
  done
done
