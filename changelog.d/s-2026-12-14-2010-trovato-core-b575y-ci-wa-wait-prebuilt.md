A CI Test shard no longer fails *Wait for Build tests* while Build tests is
succeeding. Twice (runs 49330675401 and 49135439857) one shard stopped with
"Build tests' prebuilt-tests artifact has expired" a second after the
artifact was uploaded, on a run minutes old, and turned the run red.

The cause: GitHub's artifact listing reads its `total_count` and its
`artifacts` list separately, and for a second or so after an upload is
finalized the two disagree. `scripts/ci-wait-prebuilt.sh` took any count
above zero with no usable artifact listed to mean the artifact had expired.
It also ended the step without a message when one API call failed, and an
artifact really past its day is removed from the list rather than shown as
expired, so a shard re-run after a day waited its full 40 minutes.

The script now calls the artifact expired only when its `expires_at` is in
the past, reads a count ahead of the list as "not finished yet" and asks
again on the next poll, retries a failed API call on the next poll, and
stops with a message to re-run all jobs when Build tests has succeeded and
its artifact is still not listed a minute later. The poll rate is
unchanged. `scripts/ci-scripts-test.sh` drives the script with a fake `gh`
through each of these cases, in both its Test shard and Flake gate modes.
