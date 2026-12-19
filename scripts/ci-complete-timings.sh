#!/usr/bin/env bash
# Check a downloaded run against its own Test matrix.
set -eu
dir=$1
total=$2
[[ $total =~ ^[1-9][0-9]*$ ]] || exit 1
for ((i=1; i<=total; i++)); do
  for pass in 1 2; do
    test -s "$dir/test-timings-shard-$i/pass-$pass.txt" || exit 1
  done
done
