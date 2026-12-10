CI's time budget gates now judge the code and not the runner, and a new
command, `scripts/ci-flake-hunt.sh`, reruns the integration suite as CI runs
it and counts how often each test fails.

The symptom: pull requests failed time gates they did not affect, and about
four in ten CI runs were red. In 10 of 18 failed runs on 2026-12-09 and 10 a
time gate was the only failure, and four of them went green when the same
commit was run again. Replaying every gate on the timings of 372 attempts
(2026-12-03 to 10, rebuilt from the job logs) found a cause for each:

- The suite ratchet divided every target by its shard's runner index. That
  suits a target that runs faster on a fast runner, and not one that waits
  on its own sleeps and timeouts (`performance_test`, `redis_stuck_test`,
  `cron_scheduler_test` and others), which then read up to half again too
  high on the faster of GitHub's two kinds of runner. Each target is now
  divided by its own calibration, `1 - scale + scale * index`, with a
  measured scale in `.config/ci-test-weights.txt` for the targets that do
  not move with the runner, and the index is taken over the ones that do.
  Commits measured twice split their suite verdict 28 times in 66 before,
  and none after. The measurement changed, so the baseline was re-measured
  on the run the last line came from (3133 s), with the same 5% tolerance.
- The shard budget compared wall seconds, so a slow runner took the same
  shard a fifth longer. Its targets are now calibrated the same way, while
  building, which took the same on both kinds of runner, counts as measured.
- Weights drift, the target budget and the slow test budget were tripped by
  one slow pass: a lock wait in `mail_queue_test`, four
  `zz_operator_cli_test` tests stalling for a minute in one pass. They now
  take the faster of a shard's two passes, and are calibrated too. A test
  whose slower pass alone is over three times its budget, a target whose
  slower pass alone is over its limit, and a shard over 1500 s of wall time
  (`shard_wall`) still fail, so neither statistic can hide a real slowdown.

`scripts/ci-time-budgets-test.sh` runs the gates on pairs of attempts CI
recorded and checks both that each pair gets one verdict and that a tenth
added to the suite, a doubled target or a slow new test still fails.
`scripts/ci-time-budgets.sh fit` measures the scales. The two Start MinIO
failures were a 24 minute registry outage at Chainguard and are left alone.

`scripts/ci-flake-hunt.sh --runs N [--shard K] [--filter <target>] [--out
FILE]` runs each shard's two passes N times, each on a fresh database of its
own and an emptied Redis, never stops
at a failure, and prints every test that failed, how often, and the first
line of each distinct message. CI runs it as the *Flake hunt* job on a
dispatch of the workflow (input `runs`, 5 by default) and nightly on `main`,
where it is the only job, never on a pull request. docs/testing-ci.md says how each gate measures and
how to run the hunt.
