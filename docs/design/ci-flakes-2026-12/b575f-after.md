# B575f: Coverage shards after the fix

Ten consecutive runs of `.github/workflows/ci.yml` on the fix, head
`41d4caba7` (nine dispatched with `runs=0`, and the pull request's own run
49276594240), 2026-12-14. Every Coverage shard of every run passed; none was
cancelled, and none was stopped by the watchdog. The limit is still 40
minutes (2400 s); the margin is the limit less the job's time.

The build column is each `cargo` build of the shard as `cargo test` reports
it: shard 1 builds the library unit tests, then the bundle and the targets of
other packages; shard 2 the binary targets' unit tests, then the same; shards
3 and 4 the bundle and the rest. "Least memory" is the least the runner had
available during the step (sampled every 2 s); "disk free" is at the step's
start and end; "io stall" is the worst minute's share of time a task waited on
the disk.

| Run | Shard | Result | Job time | Margin (s) | Builds | Least memory (MiB) | Disk free (GiB) | io stall (%, avg60) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 49276594240 | 1 | success | 21m05s | 1135 | 7m09s+1m03s+16.34s | 7346 | 101 to 91 | 5.87 |
| 49276594240 | 2 | success | 14m45s | 1515 | 3m35s+1m00s+12.19s | 7544 | 105 to 99 | 26.56 |
| 49276594240 | 3 | success | 14m37s | 1523 | 4m42s+18.94s | 7957 | 101 to 98 | 25.14 |
| 49276594240 | 4 | success | 13m58s | 1562 | 4m13s | 7609 | 105 to 102 | 25.80 |
| 49276612683 | 1 | success | 19m24s | 1236 | 6m44s+54.04s+12.24s | 7440 | 101 to 91 | 26.08 |
| 49276612683 | 2 | success | 15m33s | 1467 | 3m16s+59.80s+13.19s | 7846 | 101 to 96 | 21.98 |
| 49276612683 | 3 | success | 16m59s | 1381 | 5m09s+24.40s | 7840 | 101 to 98 | 17.00 |
| 49276612683 | 4 | success | 13m22s | 1598 | 3m49s | 8066 | 101 to 99 | 25.25 |
| 49276624300 | 1 | success | 21m26s | 1114 | 7m19s+1m04s+16.37s | 7261 | 101 to 91 | 6.61 |
| 49276624300 | 2 | success | 17m42s | 1338 | 4m30s+1m13s+14.23s | 7880 | 101 to 96 | 25.06 |
| 49276624300 | 3 | success | 18m49s | 1271 | 6m21s+26.17s | 7959 | 101 to 98 | 6.90 |
| 49276624300 | 4 | success | 14m41s | 1519 | 4m32s | 8022 | 101 to 99 | 23.84 |
| 49276634971 | 1 | success | 21m37s | 1103 | 7m17s+1m06s+16.52s | 7521 | 101 to 91 | 6.31 |
| 49276634971 | 2 | success | 16m58s | 1382 | 4m34s+1m18s+16.17s | 7880 | 101 to 96 | 5.99 |
| 49276634971 | 3 | success | 13m36s | 1584 | 4m06s+17.34s | 7863 | 101 to 98 | 22.52 |
| 49276634971 | 4 | success | 13m47s | 1573 | 4m36s | 8082 | 101 to 99 | 22.14 |
| 49276646604 | 1 | success | 18m54s | 1266 | 6m38s+53.69s+12.17s | 7194 | 105 to 94 | 29.74 |
| 49276646604 | 2 | success | 18m33s | 1287 | 4m19s+1m16s+17.29s | 7943 | 101 to 96 | 7.94 |
| 49276646604 | 3 | success | 15m38s | 1462 | 4m16s+19.27s | 7816 | 101 to 98 | 24.30 |
| 49276646604 | 4 | success | 15m16s | 1484 | 4m51s | 7506 | 105 to 102 | 33.58 |
| 49276658100 | 1 | success | 19m35s | 1225 | 5m46s+57.19s+13.76s | 7387 | 101 to 91 | 24.45 |
| 49276658100 | 2 | success | 16m35s | 1405 | 3m36s+1m05s+13.66s | 7906 | 101 to 96 | 24.09 |
| 49276658100 | 3 | success | 14m13s | 1547 | 4m18s+18.63s | 7491 | 105 to 102 | 26.89 |
| 49276658100 | 4 | success | 13m32s | 1588 | 4m30s | 7822 | 101 to 99 | 21.86 |
| 49276680362 | 1 | success | 20m36s | 1164 | 7m26s+1m05s+14.37s | 7470 | 101 to 91 | 20.32 |
| 49276680362 | 2 | success | 16m45s | 1395 | 4m09s+1m14s+14.47s | 7775 | 101 to 96 | 20.94 |
| 49276680362 | 3 | success | 14m24s | 1536 | 4m15s+18.33s | 7704 | 105 to 102 | 27.67 |
| 49276680362 | 4 | success | 18m12s | 1308 | 6m21s | 7938 | 101 to 99 | 8.13 |
| 49276691561 | 1 | success | 17m44s | 1336 | 5m33s+48.29s+11.77s | 7066 | 105 to 94 | 25.84 |
| 49276691561 | 2 | success | 14m24s | 1536 | 3m07s+54.33s+11.70s | 7515 | 105 to 99 | 26.22 |
| 49276691561 | 3 | success | 14m08s | 1552 | 4m14s+18.32s | 7874 | 101 to 98 | 27.31 |
| 49276691561 | 4 | success | 14m52s | 1508 | 4m58s | 7926 | 101 to 99 | 24.77 |
| 49276702294 | 1 | success | 19m40s | 1220 | 6m01s+56.61s+13.06s | 7370 | 101 to 91 | 23.86 |
| 49276702294 | 2 | success | 17m53s | 1327 | 4m03s+1m12s+16.00s | 7784 | 101 to 96 | 18.89 |
| 49276702294 | 3 | success | 19m12s | 1248 | 6m23s+26.26s | 7903 | 101 to 98 | 5.87 |
| 49276702294 | 4 | success | 16m09s | 1431 | 5m15s | 7969 | 101 to 99 | 22.39 |
| 49276713428 | 1 | success | 21m28s | 1112 | 7m08s+1m19s+17.75s | 7549 | 101 to 91 | 7.93 |
| 49276713428 | 2 | success | 19m51s | 1209 | 5m44s+1m32s+18.71s | 7885 | 101 to 96 | 6.31 |
| 49276713428 | 3 | success | 13m48s | 1572 | 4m04s+17.77s | 7661 | 105 to 102 | 25.26 |
| 49276713428 | 4 | success | 13m59s | 1561 | 4m05s | 7754 | 105 to 102 | 27.99 |

## Per shard, over the ten runs

| Shard | Fastest | Mean | Slowest | Least margin |
| --- | --- | --- | --- | --- |
| 1 | 17m44s | 20m08s | 21m37s | 18m23s |
| 2 | 14m24s | 16m53s | 19m51s | 20m09s |
| 3 | 13m36s | 15m32s | 19m12s | 20m48s |
| 4 | 13m22s | 14m46s | 18m12s | 21m48s |

## Before and after

| | Before (green `main`, 2026-12-07 to 14) | After (the ten runs) |
| --- | --- | --- |
| Shard 1 | mean 23 min, max 30 | mean 20m08s, max 21m37s |
| Shards 2 to 4 | mean 18 to 21 min, max 30 | mean 14m46s to 16m53s, max 19m51s |
| Integration build | 8 to 13 min a shard | 1 to 6 min |
| Disk used by the step (fall in free space) | 61 to 63 GB | 2 to 11 GB |
| Least memory available | 7.7 GB | 6.9 to 7.9 GB |

What each shard's report covers did not move: shard 3, for instance,
94,558 to 94,647 of 171,954 lines in 505 files over the ten runs, and the
local comparison in `b575f-before.md` found the same files and lines under
both builds.

## The watchdog, on a test that never ends

A throwaway branch (`b575f-hang-demo`, deleted) added
`crates/kernel/tests/b575f_hang_demo_test.rs`, one test looping forever,
which the partition placed in shard 2. Run 49276607797, job 151608304774:

```
the job started 31 s before this step
[watchdog +33m01s 12:06:17Z] ===== 420 s before the job limit =====
[watchdog] running: target b575f_hang_demo_test (for 24m30s)
[watchdog]   ... target/llvm-cov-target/debug/deps/ci_shard_bundle_2-... --exact b575f_hang_demo_test::this_test_never_finishes
[watchdog] tests libtest reported as running over 60 s:
[watchdog]   test this_test_never_finishes has been running for over 60 seconds
##[error]the watchdog stopped this step 210 s before the job's 2400 s limit; still running: target b575f_hang_demo_test (for 28m00s)
[watchdog +36m32s 12:09:48Z] the command exited 124; mem available 14799 MiB, swap used 0 MiB, ...
```

The job ended at 36m34s, failed, with its whole log; the other three shards
passed.
