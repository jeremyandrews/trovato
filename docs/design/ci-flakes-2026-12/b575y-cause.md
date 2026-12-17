# B575y: why a Test shard read a new artifact as expired

## The symptom

Two Test shards failed their *Wait for Build tests* step on runs minutes
old, while Build tests was succeeding, with the message the script keeps
for an artifact past its day:

- Run [49330675401](https://github.com/jeremyandrews/trovato/actions/runs/49330675401)
  (push to `main`, `59446c36`), attempt 1, shard 2/4, job 151798641110. Build
  tests' *Keep the tests for the shards* (the `upload-artifact@v4` step) ran
  16:16:45 to 16:16:51 UTC and the job completed 16:16:53. The shard's wait
  started at 16:08:38 and printed nothing until:

  ```
  2026-12-14T16:08:38.1107119Z ##[group]Run ./scripts/ci-wait-prebuilt.sh "$GITHUB_RUN_ID" "$GITHUB_RUN_ATTEMPT"
  2026-12-14T16:16:52.4155569Z ##[error]Build tests' prebuilt-tests artifact of run 49330675401 has expired (it is kept a day); re-run all of that run's jobs, not only the failed ones, to build it again
  2026-12-14T16:16:52.4162060Z ##[error]Process completed with exit code 1.
  ```

  Shards 1, 3 and 4 found the artifact between 16:17:04 and 16:17:13.
- Run [49135439857](https://github.com/jeremyandrews/trovato/actions/runs/49135439857)
  (B575d's pull request), shard 4/4, job 151148012870, with the wait still
  inline in `ci.yml`. Build tests' upload ran 16:46:07 to 16:46:12 and the
  job completed 16:46:14:

  ```
  2026-12-13T16:40:44.2521120Z ##[group]Run ...
  2026-12-13T16:46:14.2903293Z ##[error]Build tests' prebuilt-tests artifact has expired (it is kept a day); re-run all jobs, not only the failed ones, to build it again
  2026-12-13T16:46:14.2909705Z ##[error]Process completed with exit code 1.
  ```

Both failures came one or two seconds after the upload step ended, the
first poll after the artifact was finalized.

## What the artifacts API returns at that moment

The script read the listing
`repos/<repo>/actions/runs/<run>/artifacts?name=prebuilt-tests` as

```
if any(.artifacts[]; .expired | not) then "ready"
elif .total_count > 0 then "expired"
else "none" end
```

so it said "expired" for any answer whose `total_count` was above zero
while its `artifacts` array held no artifact with `expired: false`, which
includes an empty array.

`upload-artifact@v4` makes the artifact in three calls to the results
service: *CreateArtifact* when the step starts (which fixes `expires_at`,
the step's start plus `retention-days`), the blob upload, and
*FinalizeArtifact* with the size and digest. The REST listing shows the
artifact only once it is finalized: polling the fix commit's run
(49443614248) every third of a second from the upload step's start, the
listing answered `{"total_count":0,"artifacts":[]}` 8 times while the step
uploaded, then from 02:23:57 the finished artifact (`expired` false,
`created_at` 02:23:57, `expires_at` 02:23:51 the next day) 116 times, with
no partial shape between.

The listing's two halves are not read together. Polling the listing of
this pull request's own first run (49441993236) every half second around
Build tests' upload (02:01:30 to 02:01:38) recorded, as the first answer
that showed the artifact:

```
=== 02:01:37.889733000
HTTP/2.0 200 OK
Date: Tue, 15 Dec 2026 02:01:38 GMT
{"total_count":0,"artifacts":[{"id":16833757580,"name":"prebuilt-tests","size_in_bytes":704467703,"expired":false,
  "created_at":"2026-12-15T02:01:38Z","updated_at":"2026-12-15T02:01:38Z","expires_at":"2026-12-16T02:01:30Z", ...}]}
=== 02:01:38.932819000
{"total_count":1,"artifacts":[{"id":16833757580, ... "expired":false, ...}]}
```

The count and the list disagree for that first second: here the list was
ahead of the count. The failing shards did not log the answer they got, so
this is inferred, not seen: they met the same disagreement the other way
round, the count ahead of the list, `{"total_count":1,"artifacts":[]}`. For
a just-finalized artifact (`expired` false, `expires_at` a day away) that is
the only answer the old filter turns into "expired", and both failures fell
in the second after finalizing, where this disagreement was recorded.
`expires_at` was never in the past, and `expired` is false on a new
artifact, so the artifact was not expired; the script misread a count that
was ahead of its list.

Two more things the API showed while this was checked:

- An artifact past its day is not listed as `expired: true`. Run
  49135439857's artifact, two days old, now answers `{"total_count":0,
  "artifacts":[]}`, so the old "expired" message could not appear for a
  really expired artifact; a re-run shard would have waited its whole 40
  minutes instead.
- Under `set -euo pipefail` one failed `gh api` call (a 5xx, a rate limit)
  ended the step with only gh's own line and no `::error::`.

## The fix

`scripts/ci-wait-prebuilt.sh` now:

- calls the artifact ready only when it is listed with an `id`,
  `expired: false` and an `expires_at` not in the past, and expired only
  when its `expires_at` is in the past;
- reads any other answer that counts or lists the artifact as "pending"
  and asks again on the next poll, saying so in the log. That covers a
  count with no artifact listed and an artifact listed with no
  `expires_at` (with `expired` true or false); neither was seen, and both
  are tested as guards;
- treats a failed artifacts, run or job list call as no answer and asks
  again on the next poll;
- ends with an `::error::` when the step's own timeout stops it, naming
  what it last saw. When Build tests has succeeded and the artifact is
  still not listed, that is an artifact removed after its day, and the
  message says to re-run all jobs. The wait sleeps in the background so the
  signal is handled at once.

An artifact missing from the list after Build tests succeeded is not
treated as an end state before the timeout: no answer seen so far proves
it will not appear, and failing early would bring back a false failure of
the kind this fixes.

The poll rate is unchanged: one listing every 20 s and the job list every
third poll. `scripts/ci-scripts-test.sh` drives the script with a fake `gh`
and a fake `sleep` (which can send the timeout's signal) and covers each
case, checking how many polls each wait took; on the old script the
pending shapes failed as expired and the failed calls ended the step.

A related lead, not fixed here: a full re-run of a workflow replaces the
first attempt's artifact (`overwrite: true`), and the run level listing
can still show the old one while the new Build tests runs, so a shard may
accept it and then fail to download it once it is replaced. That is the
earlier "No artifacts found for ID" download failure, a separate step.
