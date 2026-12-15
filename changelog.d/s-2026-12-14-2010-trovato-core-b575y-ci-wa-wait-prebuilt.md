A CI Test shard no longer fails *Wait for Build tests* while Build tests is
succeeding. Twice (runs 49330675401 and 49135439857) one shard stopped with
"Build tests' prebuilt-tests artifact has expired" a second after the
artifact was uploaded, on a run minutes old, and turned the run red.

The cause: for a second or so after an upload is finalized, GitHub's
artifact listing can answer with a `total_count` that disagrees with its
`artifacts` list (recorded on this change's own CI run).
`scripts/ci-wait-prebuilt.sh` took any count above zero with no usable
artifact listed to mean the artifact had expired. It also ended the step
without a message when one API call failed, and an artifact really past its
day is removed from the list rather than shown as expired, so the old
message could never name that case.

The script now calls the artifact ready only when it is listed with an id,
not expired and with an `expires_at` still ahead, and expired only when that
`expires_at` is past. Any other answer that counts or lists it is asked
again on the next poll, as is a failed API call. When the step's own
timeout stops the wait, it ends with an error naming what it last saw, and
says to re-run all jobs when Build tests succeeded but the artifact is gone.
The poll rate and the timeout are unchanged. `scripts/ci-scripts-test.sh`
drives the script with a fake `gh` through each of these cases with a run
id and attempt; with `--sha`, as the Flake gate calls it, it covers finding
the run, a failed call, a pending artifact, a failed Build tests and no run
in 10 minutes.
