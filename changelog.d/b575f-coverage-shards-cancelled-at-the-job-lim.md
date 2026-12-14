CI's Coverage shards finish well inside their 40 minute limit, and a shard
that does not leaves a log naming what ran.

Symptom: in the week to 2026-12-14 four Coverage shards were cut at the job
limit, three of them with no log at all (the runner never uploaded it), and
each cost the pull request a full rerun.

Cause: every shard built each of its ~95 integration targets as its own
instrumented binary, each linking the whole kernel: 8 to 13 minutes of a 21
to 24 minute shard, and about 63 GB of the runner's disk used. A green
shard had ten minutes to spare; a slow runner (one took three minutes for the
migrations that take one second elsewhere) or a cold cache took it past the
limit, and a runner stalled under that load never closed the step.

Fix: the Coverage shard now builds under the environment
`cargo llvm-cov show-env` sets and runs its integration targets as the Test
job does, the shard's kernel targets compiled as one bundle and each run in a
process of its own (`scripts/ci-coverage-shard.sh`). The build uses 2 to 11
GB of disk instead of 63, and the shards take 13 to 22 minutes. The step runs under
`scripts/ci-watchdog.sh`, which logs each target's start and end with the
time, a heartbeat each minute with memory, swap, load, disk and pressure
stalls, a dump of what still runs seven minutes before the limit, and three
and a half minutes before it stops the step so the log, naming the target, is
kept. No limit was raised and no test left coverage.
