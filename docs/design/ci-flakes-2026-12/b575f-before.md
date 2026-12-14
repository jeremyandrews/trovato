# B575f: Coverage shards cancelled at the job limit, before the fix

Collected on 2026-12-14 from the GitHub API for `jeremyandrews/trovato`:
every run of `.github/workflows/ci.yml` created from 2026-12-07 on (981 runs,
every attempt of each), and the Coverage jobs in them (4239). The job is
`coverage` in `ci.yml`, four shards, `timeout-minutes: 40`.

## The cancellations at the job limit

A Coverage shard was cut by its 40 minute limit **four** times in the seven
days. In three of them GitHub kept no log at all (the job log endpoint
answers 404): the runner never closed the step, and the job ended at exactly
45 minutes, the limit plus the five minutes GitHub gives a cancelled job.

| Run | Attempt | Shard | Started (UTC) | Lasted | Head | Branch | What the log shows |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 48262862119 | 1 | 4 | 2026-12-09 08:39 | 40m17s | `670f986ec` | b5-performance-baseline | Log kept. The build of the shard's 94 instrumented test binaries took **26m41s** (a cold cache: setup alone took 8 min); the tests then ran normally, target after target, and were cut in `revision_history_test` one second after it started. Slow, not hung. |
| 48826724514 | 3 | 3 | 2026-12-11 17:51 | 45m00s | `526610d9b` | s-2026-12-11-0630-trovato-core-b575c-comme (PR 592) | **No log.** Setup normal (migrations 0 s, cache 33 s); the Generate coverage report step started at 17:55:51 and never closed, nor did any step after it. Attempts 1 and 2 of the same commit passed shard 3 in 21 and 17 minutes. |
| 48851018054 | 2 | 2 | 2026-12-11 19:17 | 45m00s | `7d7835163` | s-2026-12-11-0630-trovato-core-b575c-comme (PR 592) | **No log.** Same shape: setup normal, the coverage step started 19:20:37 and never closed. Attempt 1 passed shard 2 in 20 minutes. |
| 49159843984 | 1 | 3 | 2026-12-13 20:40 | 45m00s | `eded145a8` | b575n-flake-gate-every-test-a-pr-adds-or-chang | **No log.** A slow runner from its first step: Initialize containers 2m09s (26 s elsewhere), cache restore 6 min, **migrations 3m09s** (0 to 6 s elsewhere). The coverage step was cancelled at the limit, the post steps ran, then "Stop containers" never finished. |

The prompt that opened this work also named shards 3 and 4 of the bg15b
branch; no Coverage shard of that branch's nine runs lasted more than 32
minutes or was cancelled at a limit (its run 48859298904 was cancelled after
two minutes, superseded by a push).

No other job of `ci.yml` ended at 45 minutes in the same week, and no Test
shard was cut at its limit: the lost runner is a Coverage only shape.

## Every Coverage shard cancellation, 2026-12-07 to 2026-12-14

224 shard cancellations. All but the four above were a whole run being
cancelled (a newer push to the branch supersedes it, or a person cancels it):
every job of the run stops at the same moment, well inside the limit. For
those, what the record shows before the cut is that cancel, the run's
conclusion and every one of its jobs stopping together; their step logs were
not read, as a superseded job says nothing about the limit.

The four jobs of run 49184436698's attempt 2 were cancelled before they
started: GitHub records their start (carried over from attempt 1's queue)
29 to 36 s after their end, so they show as 0m00s.

| Started (UTC) | Run | Attempt | Shard | Lasted | Head | Kind |
| --- | --- | --- | --- | --- | --- | --- |
| 2026-12-07T17:38:33Z | 47881213050 | 1 | 4 | 17m08s | `50cd23174` | superseded (run cancelled) |
| 2026-12-07T17:38:33Z | 47881213050 | 1 | 1 | 17m36s | `50cd23174` | superseded (run cancelled) |
| 2026-12-07T17:38:34Z | 47881213050 | 1 | 2 | 17m11s | `50cd23174` | superseded (run cancelled) |
| 2026-12-07T17:38:36Z | 47881213050 | 1 | 3 | 17m14s | `50cd23174` | superseded (run cancelled) |
| 2026-12-07T17:55:10Z | 47884470676 | 1 | 3 | 7m05s | `869996eb6` | superseded (run cancelled) |
| 2026-12-07T17:55:10Z | 47884470676 | 1 | 2 | 7m06s | `869996eb6` | superseded (run cancelled) |
| 2026-12-07T17:55:10Z | 47884470676 | 1 | 1 | 7m07s | `869996eb6` | superseded (run cancelled) |
| 2026-12-07T17:55:10Z | 47884470676 | 1 | 4 | 8m40s | `869996eb6` | superseded (run cancelled) |
| 2026-12-07T19:36:45Z | 47901509920 | 1 | 1 | 1m37s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:36:45Z | 47901509920 | 1 | 2 | 1m37s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:36:54Z | 47901509920 | 1 | 4 | 1m27s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:36:55Z | 47901509920 | 1 | 3 | 1m27s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:26Z | 47901617505 | 1 | 1 | 0m41s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:26Z | 47901617505 | 1 | 2 | 0m41s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:28Z | 47901620901 | 1 | 4 | 0m41s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:28Z | 47901620901 | 1 | 3 | 0m41s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:28Z | 47901620901 | 1 | 2 | 0m41s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:28Z | 47901620901 | 1 | 1 | 0m41s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:28Z | 47901617505 | 1 | 4 | 0m55s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:28Z | 47901617505 | 1 | 3 | 0m56s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:29Z | 47901623937 | 1 | 2 | 0m41s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:30Z | 47901623937 | 1 | 4 | 0m40s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:30Z | 47901623937 | 1 | 3 | 0m40s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:30Z | 47901623937 | 1 | 1 | 0m40s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:31Z | 47901627524 | 1 | 3 | 0m40s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:31Z | 47901627524 | 1 | 1 | 0m40s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:31Z | 47901627524 | 1 | 2 | 0m40s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:37:32Z | 47901627524 | 1 | 4 | 0m39s | `ed2409752` | superseded (run cancelled) |
| 2026-12-07T19:48:53Z | 47903733363 | 1 | 4 | 5m44s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:53Z | 47903733363 | 1 | 2 | 5m52s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:53Z | 47903733363 | 1 | 1 | 5m53s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:53Z | 47903733363 | 1 | 3 | 5m54s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:55Z | 47903746179 | 1 | 2 | 5m37s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:55Z | 47903746179 | 1 | 3 | 5m37s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:55Z | 47903746179 | 1 | 1 | 5m37s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:55Z | 47903746179 | 1 | 4 | 5m38s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:55Z | 47903740022 | 1 | 2 | 5m53s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:57Z | 47903752681 | 1 | 2 | 5m37s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:57Z | 47903752681 | 1 | 1 | 5m37s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:57Z | 47903752681 | 1 | 4 | 5m37s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:48:57Z | 47903752681 | 1 | 3 | 5m37s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:49:03Z | 47903777570 | 1 | 2 | 5m32s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:49:03Z | 47903777570 | 1 | 1 | 5m32s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:49:03Z | 47903777570 | 1 | 4 | 5m32s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:49:03Z | 47903777570 | 1 | 3 | 5m32s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:49:12Z | 47903740022 | 1 | 1 | 5m35s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:50:33Z | 47903740022 | 1 | 4 | 4m04s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-07T19:53:13Z | 47903740022 | 1 | 3 | 1m33s | `b3d13e9b4` | superseded (run cancelled) |
| 2026-12-08T02:14:29Z | 47969175819 | 1 | 3 | 4m38s | `f861ea722` | superseded (run cancelled) |
| 2026-12-08T02:14:29Z | 47969175819 | 1 | 1 | 4m38s | `f861ea722` | superseded (run cancelled) |
| 2026-12-08T02:14:29Z | 47969175819 | 1 | 2 | 4m39s | `f861ea722` | superseded (run cancelled) |
| 2026-12-08T02:14:39Z | 47969175819 | 1 | 4 | 4m29s | `f861ea722` | superseded (run cancelled) |
| 2026-12-09T08:39:09Z | 48262862119 | 1 | 4 | 40m17s | `670f986ec` | **job limit** |
| 2026-12-09T19:35:37Z | 48387721096 | 1 | 4 | 15m54s | `2eae9835f` | superseded (run cancelled) |
| 2026-12-09T19:36:02Z | 48387721096 | 1 | 1 | 15m31s | `2eae9835f` | superseded (run cancelled) |
| 2026-12-09T19:37:14Z | 48387721096 | 1 | 2 | 14m18s | `2eae9835f` | superseded (run cancelled) |
| 2026-12-09T22:59:05Z | 48425877797 | 1 | 1 | 6m10s | `a7268ca52` | superseded (run cancelled) |
| 2026-12-09T22:59:05Z | 48425877797 | 1 | 3 | 6m11s | `a7268ca52` | superseded (run cancelled) |
| 2026-12-09T22:59:05Z | 48425877797 | 1 | 2 | 6m12s | `a7268ca52` | superseded (run cancelled) |
| 2026-12-09T22:59:06Z | 48425877797 | 1 | 4 | 6m10s | `a7268ca52` | superseded (run cancelled) |
| 2026-12-10T08:07:27Z | 48501658882 | 1 | 1 | 21m47s | `35d4db700` | superseded (run cancelled) |
| 2026-12-10T08:07:40Z | 48501658882 | 1 | 2 | 21m30s | `35d4db700` | superseded (run cancelled) |
| 2026-12-10T12:48:58Z | 48549505661 | 1 | 1 | 20m59s | `41803bf6f` | superseded (run cancelled) |
| 2026-12-10T13:04:57Z | 48552063028 | 1 | 2 | 4m48s | `41460bcae` | superseded (run cancelled) |
| 2026-12-10T13:06:11Z | 48552063028 | 1 | 4 | 3m47s | `41460bcae` | superseded (run cancelled) |
| 2026-12-10T13:06:14Z | 48552063028 | 1 | 3 | 3m43s | `41460bcae` | superseded (run cancelled) |
| 2026-12-10T13:06:32Z | 48552063028 | 1 | 1 | 3m32s | `41460bcae` | superseded (run cancelled) |
| 2026-12-10T13:07:54Z | 48552879327 | 1 | 1 | 1m48s | `0990047f7` | superseded (run cancelled) |
| 2026-12-10T13:07:54Z | 48552879327 | 1 | 2 | 1m48s | `0990047f7` | superseded (run cancelled) |
| 2026-12-10T13:07:54Z | 48552879327 | 1 | 3 | 1m48s | `0990047f7` | superseded (run cancelled) |
| 2026-12-10T13:07:54Z | 48552879327 | 1 | 4 | 1m48s | `0990047f7` | superseded (run cancelled) |
| 2026-12-10T13:09:21Z | 48553138833 | 1 | 1 | 0m22s | `bc85acf56` | superseded (run cancelled) |
| 2026-12-10T13:09:21Z | 48553138833 | 1 | 3 | 0m23s | `bc85acf56` | superseded (run cancelled) |
| 2026-12-10T13:09:21Z | 48553138833 | 1 | 4 | 0m23s | `bc85acf56` | superseded (run cancelled) |
| 2026-12-10T13:09:21Z | 48553138833 | 1 | 2 | 0m23s | `bc85acf56` | superseded (run cancelled) |
| 2026-12-10T13:10:11Z | 48553173165 | 1 | 1 | 18m45s | `792635a43` | superseded (run cancelled) |
| 2026-12-10T13:10:30Z | 48553173165 | 1 | 3 | 18m28s | `792635a43` | superseded (run cancelled) |
| 2026-12-10T13:10:30Z | 48553173165 | 1 | 4 | 18m31s | `792635a43` | superseded (run cancelled) |
| 2026-12-10T16:46:34Z | 48596958127 | 1 | 2 | 0m52s | `f258a474e` | superseded (run cancelled) |
| 2026-12-10T16:46:34Z | 48596958127 | 1 | 3 | 0m52s | `f258a474e` | superseded (run cancelled) |
| 2026-12-10T16:46:35Z | 48596958127 | 1 | 4 | 0m51s | `f258a474e` | superseded (run cancelled) |
| 2026-12-10T16:46:35Z | 48596958127 | 1 | 1 | 0m51s | `f258a474e` | superseded (run cancelled) |
| 2026-12-10T16:47:31Z | 48597039948 | 1 | 3 | 16m39s | `4ea15b3ae` | superseded (run cancelled) |
| 2026-12-10T16:47:44Z | 48597039948 | 1 | 4 | 16m26s | `4ea15b3ae` | superseded (run cancelled) |
| 2026-12-10T16:48:45Z | 48597039948 | 1 | 1 | 15m24s | `4ea15b3ae` | superseded (run cancelled) |
| 2026-12-10T16:52:36Z | 48597039948 | 1 | 2 | 12m01s | `4ea15b3ae` | superseded (run cancelled) |
| 2026-12-10T18:49:30Z | 48620771314 | 1 | 2 | 22m37s | `26d45ac6f` | superseded (run cancelled) |
| 2026-12-10T18:49:30Z | 48620771314 | 1 | 4 | 22m37s | `26d45ac6f` | superseded (run cancelled) |
| 2026-12-10T18:49:30Z | 48620771314 | 1 | 1 | 22m37s | `26d45ac6f` | superseded (run cancelled) |
| 2026-12-10T18:49:30Z | 48620771314 | 1 | 3 | 22m37s | `26d45ac6f` | superseded (run cancelled) |
| 2026-12-10T18:56:20Z | 48619673594 | 1 | 2 | 16m05s | `0bf451770` | superseded (run cancelled) |
| 2026-12-10T18:59:56Z | 48619673594 | 1 | 3 | 12m28s | `0bf451770` | superseded (run cancelled) |
| 2026-12-10T19:01:47Z | 48619673594 | 1 | 4 | 10m39s | `0bf451770` | superseded (run cancelled) |
| 2026-12-10T19:03:35Z | 48619673594 | 1 | 1 | 8m50s | `0bf451770` | superseded (run cancelled) |
| 2026-12-10T19:53:36Z | 48633382438 | 1 | 1 | 20m55s | `1281c63bb` | superseded (run cancelled) |
| 2026-12-10T19:54:44Z | 48633382438 | 1 | 2 | 19m46s | `1281c63bb` | superseded (run cancelled) |
| 2026-12-10T19:54:57Z | 48633382438 | 1 | 3 | 19m33s | `1281c63bb` | superseded (run cancelled) |
| 2026-12-11T02:55:20Z | 48701880964 | 1 | 3 | 16m46s | `a81c8e1a1` | superseded (run cancelled) |
| 2026-12-11T02:55:31Z | 48701880964 | 1 | 1 | 16m36s | `a81c8e1a1` | superseded (run cancelled) |
| 2026-12-11T02:55:31Z | 48701880964 | 1 | 2 | 16m36s | `a81c8e1a1` | superseded (run cancelled) |
| 2026-12-11T17:51:58Z | 48826724514 | 3 | 3 | 45m00s | `526610d9b` | **job limit** |
| 2026-12-11T19:17:39Z | 48851018054 | 2 | 2 | 45m00s | `7d7835163` | **job limit** |
| 2026-12-11T19:39:31Z | 48859298904 | 1 | 3 | 2m33s | `6a878a2e4` | superseded (run cancelled) |
| 2026-12-11T19:39:47Z | 48859298904 | 1 | 4 | 2m19s | `6a878a2e4` | superseded (run cancelled) |
| 2026-12-12T01:30:29Z | 48912240308 | 1 | 1 | 16m42s | `5fa37dc55` | superseded (run cancelled) |
| 2026-12-12T01:39:55Z | 48914277218 | 1 | 3 | 6m58s | `196ae99c1` | superseded (run cancelled) |
| 2026-12-12T01:40:24Z | 48914277218 | 1 | 4 | 6m44s | `196ae99c1` | superseded (run cancelled) |
| 2026-12-12T01:42:10Z | 48914277218 | 1 | 1 | 5m07s | `196ae99c1` | superseded (run cancelled) |
| 2026-12-12T01:42:19Z | 48914277218 | 1 | 2 | 4m50s | `196ae99c1` | superseded (run cancelled) |
| 2026-12-12T02:42:33Z | 48919399681 | 1 | 4 | 20m44s | `5052ef171` | superseded (run cancelled) |
| 2026-12-12T02:42:50Z | 48920832781 | 1 | 1 | 20m09s | `f8f0d0ef9` | superseded (run cancelled) |
| 2026-12-12T02:50:58Z | 48920832781 | 1 | 4 | 12m18s | `f8f0d0ef9` | superseded (run cancelled) |
| 2026-12-12T02:55:31Z | 48920832781 | 1 | 3 | 7m45s | `f8f0d0ef9` | superseded (run cancelled) |
| 2026-12-12T02:55:39Z | 48920832781 | 1 | 2 | 7m37s | `f8f0d0ef9` | superseded (run cancelled) |
| 2026-12-12T03:03:50Z | 48922891885 | 1 | 4 | 32m40s | `a1fc8ff78` | superseded (run cancelled) |
| 2026-12-12T03:03:50Z | 48922891885 | 1 | 1 | 32m40s | `a1fc8ff78` | superseded (run cancelled) |
| 2026-12-12T03:11:03Z | 48923598917 | 1 | 1 | 38m48s | `da75d9fd4` | superseded (run cancelled) |
| 2026-12-12T03:11:03Z | 48923598917 | 1 | 4 | 38m48s | `da75d9fd4` | superseded (run cancelled) |
| 2026-12-12T03:14:18Z | 48922704016 | 1 | 4 | 22m38s | `fe8d62e13` | superseded (run cancelled) |
| 2026-12-12T03:20:40Z | 48922704016 | 1 | 1 | 16m08s | `fe8d62e13` | superseded (run cancelled) |
| 2026-12-12T03:25:51Z | 48922891885 | 1 | 2 | 11m10s | `a1fc8ff78` | superseded (run cancelled) |
| 2026-12-12T03:29:45Z | 48922891885 | 1 | 3 | 7m10s | `a1fc8ff78` | superseded (run cancelled) |
| 2026-12-12T03:41:21Z | 48923598917 | 1 | 2 | 10m29s | `da75d9fd4` | superseded (run cancelled) |
| 2026-12-12T03:42:35Z | 48923598917 | 1 | 3 | 9m41s | `da75d9fd4` | superseded (run cancelled) |
| 2026-12-12T05:47:14Z | 48938069570 | 1 | 1 | 9m00s | `85a4786b6` | superseded (run cancelled) |
| 2026-12-12T05:47:15Z | 48938069570 | 1 | 3 | 10m49s | `85a4786b6` | superseded (run cancelled) |
| 2026-12-12T05:47:26Z | 48938069570 | 1 | 4 | 11m08s | `85a4786b6` | superseded (run cancelled) |
| 2026-12-12T05:47:38Z | 48938069570 | 1 | 2 | 10m17s | `85a4786b6` | superseded (run cancelled) |
| 2026-12-12T08:21:12Z | 48950983712 | 1 | 1 | 25m23s | `36cea8c20` | superseded (run cancelled) |
| 2026-12-12T10:30:51Z | 48963543530 | 1 | 2 | 14m03s | `91afe77bd` | superseded (run cancelled) |
| 2026-12-12T10:30:51Z | 48963543530 | 1 | 4 | 14m04s | `91afe77bd` | superseded (run cancelled) |
| 2026-12-12T10:31:00Z | 48963543530 | 1 | 3 | 13m54s | `91afe77bd` | superseded (run cancelled) |
| 2026-12-12T10:31:01Z | 48963543530 | 1 | 1 | 15m26s | `91afe77bd` | superseded (run cancelled) |
| 2026-12-12T10:41:55Z | 48964540719 | 1 | 3 | 2m46s | `32b68115a` | superseded (run cancelled) |
| 2026-12-12T10:41:55Z | 48964540719 | 1 | 2 | 2m46s | `32b68115a` | superseded (run cancelled) |
| 2026-12-12T10:41:55Z | 48964540719 | 1 | 4 | 2m53s | `32b68115a` | superseded (run cancelled) |
| 2026-12-12T10:42:06Z | 48964540719 | 1 | 1 | 2m39s | `32b68115a` | superseded (run cancelled) |
| 2026-12-12T14:41:45Z | 48986902454 | 1 | 3 | 20m02s | `df32a20a1` | superseded (run cancelled) |
| 2026-12-12T14:41:45Z | 48986902454 | 1 | 1 | 20m04s | `df32a20a1` | superseded (run cancelled) |
| 2026-12-12T15:00:46Z | 48988782454 | 1 | 3 | 0m42s | `76b458836` | superseded (run cancelled) |
| 2026-12-12T15:00:48Z | 48988782454 | 1 | 1 | 0m55s | `76b458836` | superseded (run cancelled) |
| 2026-12-12T15:00:54Z | 48988782454 | 1 | 2 | 0m50s | `76b458836` | superseded (run cancelled) |
| 2026-12-12T15:00:59Z | 48988782454 | 1 | 4 | 0m32s | `76b458836` | superseded (run cancelled) |
| 2026-12-12T21:25:09Z | 49028166849 | 1 | 4 | 0m41s | `936a2f713` | superseded (run cancelled) |
| 2026-12-12T21:25:09Z | 49028166849 | 1 | 2 | 0m54s | `936a2f713` | superseded (run cancelled) |
| 2026-12-12T21:25:09Z | 49028166849 | 1 | 1 | 0m54s | `936a2f713` | superseded (run cancelled) |
| 2026-12-12T21:25:09Z | 49028166849 | 1 | 3 | 0m55s | `936a2f713` | superseded (run cancelled) |
| 2026-12-12T23:18:23Z | 49039338800 | 1 | 3 | 0m15s | `13aa50a02` | superseded (run cancelled) |
| 2026-12-12T23:18:23Z | 49039338800 | 1 | 2 | 0m15s | `13aa50a02` | superseded (run cancelled) |
| 2026-12-12T23:18:23Z | 49039338800 | 1 | 1 | 0m16s | `13aa50a02` | superseded (run cancelled) |
| 2026-12-12T23:18:23Z | 49039338800 | 1 | 4 | 0m16s | `13aa50a02` | superseded (run cancelled) |
| 2026-12-13T05:47:40Z | 49073386085 | 1 | 1 | 8m25s | `ed324cf7b` | superseded (run cancelled) |
| 2026-12-13T05:47:40Z | 49073386085 | 1 | 2 | 8m25s | `ed324cf7b` | superseded (run cancelled) |
| 2026-12-13T05:47:40Z | 49073386085 | 1 | 4 | 8m26s | `ed324cf7b` | superseded (run cancelled) |
| 2026-12-13T05:47:40Z | 49073386085 | 1 | 3 | 8m26s | `ed324cf7b` | superseded (run cancelled) |
| 2026-12-13T13:47:07Z | 49117358733 | 1 | 4 | 14m26s | `3bb97d23e` | superseded (run cancelled) |
| 2026-12-13T13:47:07Z | 49117358733 | 1 | 3 | 14m26s | `3bb97d23e` | superseded (run cancelled) |
| 2026-12-13T13:47:09Z | 49117361678 | 1 | 1 | 14m26s | `4666b795d` | superseded (run cancelled) |
| 2026-12-13T13:47:09Z | 49117361678 | 1 | 2 | 14m26s | `4666b795d` | superseded (run cancelled) |
| 2026-12-13T13:50:59Z | 49117361678 | 1 | 3 | 10m54s | `4666b795d` | superseded (run cancelled) |
| 2026-12-13T13:56:09Z | 49117361678 | 1 | 4 | 5m44s | `4666b795d` | superseded (run cancelled) |
| 2026-12-13T13:59:27Z | 49117358733 | 1 | 1 | 2m11s | `3bb97d23e` | superseded (run cancelled) |
| 2026-12-13T13:59:45Z | 49117358733 | 1 | 2 | 2m03s | `3bb97d23e` | superseded (run cancelled) |
| 2026-12-13T14:01:21Z | 49118786907 | 1 | 3 | 12m25s | `8e0a8fcbb` | superseded (run cancelled) |
| 2026-12-13T14:01:21Z | 49118786907 | 1 | 1 | 12m25s | `8e0a8fcbb` | superseded (run cancelled) |
| 2026-12-13T14:01:21Z | 49118786907 | 1 | 4 | 12m25s | `8e0a8fcbb` | superseded (run cancelled) |
| 2026-12-13T14:01:21Z | 49118786907 | 1 | 2 | 12m25s | `8e0a8fcbb` | superseded (run cancelled) |
| 2026-12-13T14:15:14Z | 49118857511 | 1 | 3 | 10m29s | `ab086e79e` | superseded (run cancelled) |
| 2026-12-13T14:15:52Z | 49118857511 | 1 | 2 | 9m50s | `ab086e79e` | superseded (run cancelled) |
| 2026-12-13T14:18:20Z | 49118857511 | 1 | 1 | 7m23s | `ab086e79e` | superseded (run cancelled) |
| 2026-12-13T14:21:51Z | 49120926480 | 1 | 2 | 3m33s | `2f16f9c71` | superseded (run cancelled) |
| 2026-12-13T14:21:51Z | 49120926480 | 1 | 3 | 3m33s | `2f16f9c71` | superseded (run cancelled) |
| 2026-12-13T14:21:51Z | 49120926480 | 1 | 1 | 3m33s | `2f16f9c71` | superseded (run cancelled) |
| 2026-12-13T14:21:51Z | 49120926480 | 1 | 4 | 3m33s | `2f16f9c71` | superseded (run cancelled) |
| 2026-12-13T14:24:15Z | 49118857511 | 1 | 4 | 1m26s | `ab086e79e` | superseded (run cancelled) |
| 2026-12-13T14:25:00Z | 49121252885 | 1 | 1 | 1m08s | `0bc64b773` | superseded (run cancelled) |
| 2026-12-13T14:25:00Z | 49121252885 | 1 | 2 | 1m08s | `0bc64b773` | superseded (run cancelled) |
| 2026-12-13T14:25:00Z | 49121252885 | 1 | 3 | 1m08s | `0bc64b773` | superseded (run cancelled) |
| 2026-12-13T14:25:45Z | 49121252885 | 1 | 4 | 0m25s | `0bc64b773` | superseded (run cancelled) |
| 2026-12-13T20:40:12Z | 49159843984 | 1 | 3 | 45m00s | `eded145a8` | **job limit** |
| 2026-12-14T00:21:02Z | 49184413582 | 1 | 3 | 4m31s | `12b88f574` | superseded (run cancelled) |
| 2026-12-14T00:21:02Z | 49184413582 | 1 | 2 | 4m31s | `12b88f574` | superseded (run cancelled) |
| 2026-12-14T00:21:12Z | 49184436698 | 1 | 2 | 0m29s | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:21:13Z | 49184436698 | 1 | 3 | 0m28s | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:21:13Z | 49184436698 | 1 | 1 | 0m28s | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:21:13Z | 49184436698 | 1 | 4 | 0m28s | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:21:15Z | 49184413582 | 1 | 1 | 4m19s | `12b88f574` | superseded (run cancelled) |
| 2026-12-14T00:21:15Z | 49184413582 | 1 | 4 | 4m19s | `12b88f574` | superseded (run cancelled) |
| 2026-12-14T00:22:10Z | 49184436698 | 2 | 3 | 0m00s (see below) | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:22:10Z | 49184436698 | 2 | 2 | 0m00s (see below) | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:22:10Z | 49184436698 | 2 | 4 | 0m00s (see below) | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:22:17Z | 49184436698 | 2 | 1 | 0m00s (see below) | `09365de70` | superseded (run cancelled) |
| 2026-12-14T01:18:50Z | 49190386330 | 1 | 4 | 22m54s | `7c846e085` | superseded (run cancelled) |
| 2026-12-14T01:22:07Z | 49190386330 | 1 | 1 | 19m52s | `7c846e085` | superseded (run cancelled) |
| 2026-12-14T01:35:00Z | 49190746841 | 1 | 3 | 14m24s | `a6cc4fef8` | superseded (run cancelled) |
| 2026-12-14T01:35:31Z | 49192717262 | 1 | 3 | 9m48s | `ec7805a69` | superseded (run cancelled) |
| 2026-12-14T01:35:31Z | 49192717262 | 1 | 1 | 9m48s | `ec7805a69` | superseded (run cancelled) |
| 2026-12-14T01:37:03Z | 49190746841 | 1 | 1 | 12m20s | `a6cc4fef8` | superseded (run cancelled) |
| 2026-12-14T01:41:29Z | 49192717262 | 1 | 4 | 4m07s | `ec7805a69` | superseded (run cancelled) |
| 2026-12-14T01:41:58Z | 49192717262 | 1 | 2 | 3m30s | `ec7805a69` | superseded (run cancelled) |
| 2026-12-14T01:45:37Z | 49190746841 | 1 | 2 | 3m50s | `a6cc4fef8` | superseded (run cancelled) |
| 2026-12-14T01:45:40Z | 49190746841 | 1 | 4 | 3m38s | `a6cc4fef8` | superseded (run cancelled) |
| 2026-12-14T02:34:14Z | 49199313002 | 1 | 3 | 19m27s | `bee2fe244` | superseded (run cancelled) |
| 2026-12-14T02:34:14Z | 49199313002 | 1 | 4 | 19m27s | `bee2fe244` | superseded (run cancelled) |
| 2026-12-14T02:34:14Z | 49199313002 | 1 | 1 | 19m28s | `bee2fe244` | superseded (run cancelled) |
| 2026-12-14T02:34:15Z | 49199313002 | 1 | 2 | 19m27s | `bee2fe244` | superseded (run cancelled) |
| 2026-12-14T05:21:17Z | 49218758200 | 1 | 3 | 0m04s | `e55411107` | superseded (run cancelled) |
| 2026-12-14T05:21:17Z | 49218758200 | 1 | 2 | 0m04s | `e55411107` | superseded (run cancelled) |
| 2026-12-14T05:21:17Z | 49218758200 | 1 | 4 | 0m04s | `e55411107` | superseded (run cancelled) |
| 2026-12-14T05:21:17Z | 49218758200 | 1 | 1 | 0m04s | `e55411107` | superseded (run cancelled) |
| 2026-12-14T05:53:52Z | 49222852239 | 1 | 4 | 5m21s | `543ab49cf` | superseded (run cancelled) |
| 2026-12-14T05:53:52Z | 49222852239 | 1 | 1 | 5m21s | `543ab49cf` | superseded (run cancelled) |
| 2026-12-14T05:53:52Z | 49222852239 | 1 | 2 | 5m21s | `543ab49cf` | superseded (run cancelled) |
| 2026-12-14T05:53:52Z | 49222852239 | 1 | 3 | 5m21s | `543ab49cf` | superseded (run cancelled) |
| 2026-12-14T05:53:57Z | 49222864047 | 1 | 3 | 8m26s | `6747809e8` | superseded (run cancelled) |
| 2026-12-14T06:01:08Z | 49222864047 | 1 | 2 | 1m30s | `6747809e8` | superseded (run cancelled) |
| 2026-12-14T06:01:32Z | 49222864047 | 1 | 1 | 1m06s | `6747809e8` | superseded (run cancelled) |
| 2026-12-14T06:01:45Z | 49222864047 | 1 | 4 | 0m55s | `6747809e8` | superseded (run cancelled) |
| 2026-12-14T07:06:11Z | 49232384653 | 1 | 4 | 0m28s | `e0370b8ad` | superseded (run cancelled) |
| 2026-12-14T07:06:11Z | 49232384653 | 1 | 3 | 0m28s | `e0370b8ad` | superseded (run cancelled) |
| 2026-12-14T07:06:12Z | 49232384653 | 1 | 2 | 0m28s | `e0370b8ad` | superseded (run cancelled) |
| 2026-12-14T07:06:12Z | 49232384653 | 1 | 1 | 0m28s | `e0370b8ad` | superseded (run cancelled) |
| 2026-12-14T09:20:26Z | 49249917447 | 1 | 3 | 17m43s | `a7f6e5593` | superseded (run cancelled) |
| 2026-12-14T09:36:57Z | 49253310812 | 1 | 2 | 1m24s | `8efcaccdf` | superseded (run cancelled) |

## Green Coverage shards on `main`, per day

Every successful Coverage shard of a push to `main`, minutes as min / mean /
max (from job start to job end; the limit is 40).

| Day | Runs | Shard 1 | Shard 2 | Shard 3 | Shard 4 |
| --- | --- | --- | --- | --- | --- |
| 2026-12-07 | 12 | 19 / 22 / 26 | 17 / 22 / 25 | 14 / 19 / 23 | 14 / 18 / 23 |
| 2026-12-08 | 25 | 18 / 21 / 25 | 16 / 18 / 20 | 14 / 17 / 23 | 14 / 16 / 19 |
| 2026-12-09 | 16 | 19 / 22 / 26 | 16 / 19 / 21 | 16 / 18 / 21 | 14 / 18 / 22 |
| 2026-12-10 | 22 | 18 / 22 / 26 | 17 / 19 / 23 | 15 / 18 / 23 | 14 / 17 / 23 |
| 2026-12-11 | 20 | 20 / 24 / 28 | 17 / 20 / 25 | 17 / 20 / 24 | 16 / 19 / 22 |
| 2026-12-12 | 22 | 21 / 23 / 26 | 17 / 21 / 25 | 16 / 19 / 22 | 18 / 20 / 23 |
| 2026-12-13 | 20 | 20 / 25 / 30 | 18 / 21 / 26 | 17 / 22 / 30 | 17 / 21 / 28 |
| 2026-12-14 | 5 | 22 / 24 / 26 | 19 / 21 / 24 | 17 / 21 / 24 | 18 / 21 / 22 |

The trend is up, slowly, though not from the first day. Daily means, in
minutes, on 2026-12-07, 08, 13 and 14: shard 1 22, 21, 25, 24; shard 2 22,
18, 21, 21; shard 3 19, 17, 22, 21; shard 4 18, 16, 21, 21. Shard 2's
2026-12-07 mean is as high as any later one; from 2026-12-08, the week's
fastest day for every shard, each mean rose three to five minutes. The worst
green shard reached 30 minutes on 2026-12-13. Every run is listed under
"Green Coverage shards on `main`, per run" at the end. A healthy shard still finishes
with ten minutes to spare; what crosses the limit is a shard on a slow or
wedged runner.

## Where a green shard's time goes

Eight green shards of `main` (runs 49236375883 and 49246581734): of a 21 to
24 minute job, setup takes 4 to 8 minutes, **building the instrumented test
binaries 8 to 13** (`cargo llvm-cov` builds each of the shard's ~95
integration targets as a binary of its own, every one linking the whole
kernel, and shards 1 and 2 build the unit tests besides), and running the
tests 6 to 9.

| Job | Shard | Builds | Build phase | Integration run |
| --- | --- | --- | --- | --- |
| 151505923338 | 1 | 7m27s units, 4m17s integration | 13m11s | 9m05s |
| 151505923276 | 2 | 4m08s bins, 5m33s integration | 9m53s | 8m56s |
| 151505923208 | 3 | 7m37s | 7m46s | 6m08s |
| 151505923289 | 4 | 8m54s | 8m58s | 9m16s |
| 151472129823 | 1 | 5m45s units, 5m24s integration | 12m18s | 7m29s |
| 151472129238 | 2 | 3m26s bins, 6m22s integration | 10m04s | 6m55s |
| 151472129181 | 3 | 10m15s | 10m25s | 9m44s |
| 151472129879 | 4 | 8m14s | 8m16s | 6m20s |

## What the watchdog showed on the old build

The first commit of B575f only wrapped the step in `scripts/ci-watchdog.sh`
and changed nothing else. Three shards of run 49259781126 (head `32b3cd3e3`,
one binary per target as before):

| Job | Shard | Job time | Integration build | Least memory available | Disk free, step start to end |
| --- | --- | --- | --- | --- | --- |
| 151550555551 | 2 | 21m18s | 3m24s bins, 5m19s integration | 7741 MiB, no swap | 101 GiB to 38 GiB |
| 151550555423 | 3 | 22m01s | 10m04s | 7736 MiB, no swap | 101 GiB to 38 GiB |
| 151550555505 | 4 | 23m12s | 9m23s | 7842 MiB, no swap | 101 GiB to 40 GiB |

Memory was never short (a 16 GB runner kept 7.7 GB free at the build's
peak), so the lost runners were not an out of memory thrash. What the shard
did instead was use **61 to 63 GB** of the runner's disk (the fall in free
space from the step's start to its end, as `df` reports it, so a file
written and deleted inside the step does not count) in about twenty minutes, nearly all of it the build: each of ~95 instrumented test binaries
links the whole kernel. That build was 8 to 13 minutes of every shard, and
it is the part a slow runner stretches most (run 49159843984's runner took
3 minutes for a 1 second migration step before the shard began).

## The cause

Slow, as far as the evidence reaches. The one shard with a log
(48262862119) hung on nothing: it was still moving from target to target
when it was cut, after a 27 minute build on a cold cache. The three shards
that lost their logs cannot show what they ran, so a hang there is not ruled
out by their own record; what points away from one is that the two of PR 592
passed on the same commit in 17 to 21 minutes, that no green or watched shard
since (the old build's watched shards above, and the forty after the fix)
ever had a target run past its normal time, and that 49159843984's runner
was slow before the shard began. A green shard left ten of its
forty minutes; a shard on a slow runner, or with a cold build, spent them in
the build of ~95 separate instrumented binaries and the 63 GB of disk it
takes. For
the three shards with no log, the last step is an inference, as nothing of
theirs survived: a runner stalled under that load did not close the step or
upload its log (49159843984's runner was slow before the shard began, and
hung again in "Stop containers" after the cancel).

## Locally, shard 3 old and new (Mac Studio, 2026-12-14)

The same shard 3, one after the other on one database, under the watchdog:
the old script from `origin/main` (one binary per target) and the new one
(the bundle).

| Build | Shard time | Report |
| --- | --- | --- |
| one binary per target | 13m17s | 95,007 of 171,165 lines in 503 files |
| the bundle | 8m17s | 95,228 of 171,165 lines in 503 files |

The same 503 files and the same 171,165 lines; the hits differ in eight
kernel files (`routes/admin_content_type.rs` +203, `routes/feed.rs` -13, the
rest within 16), which is what data left in the shared database by the first
run changes, not a test missing.

## Green Coverage shards on `main`, per run

Every run of a push to `main` from 2026-12-07 on with a green Coverage
shard, one row per attempt, each shard's job time (job start to job end). A
blank shard did not pass in that attempt.

| Started (UTC) | Run | Attempt | Head | Shard 1 | Shard 2 | Shard 3 | Shard 4 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 2026-12-07T00:29Z | 47722434016 | 1 | `2f92cf480` | 21m42s | 25m02s | 19m58s | 22m34s |
| 2026-12-07T01:16Z | 47722434016 | 2 | `2f92cf480` | 18m52s | 20m08s | 20m08s | 18m21s |
| 2026-12-07T02:52Z | 47738472784 | 1 | `8843f57c2` | 23m43s | 19m12s | 15m46s | 15m12s |
| 2026-12-07T06:43Z | 47766029898 | 1 | `71d57f33f` | 26m25s | 23m45s | 19m17s | 21m52s |
| 2026-12-07T06:43Z | 47766029898 | 2 | `71d57f33f` | 26m25s | 23m45s | 19m17s | 21m52s |
| 2026-12-07T08:40Z | 47782605572 | 1 | `89f9f38e9` | 19m11s | 23m26s | 22m42s | 17m52s |
| 2026-12-07T09:27Z | 47788831315 | 1 | `3111b8ae3` | 23m28s | 21m41s | 17m32s | 17m20s |
| 2026-12-07T09:27Z | 47788831315 | 2 | `3111b8ae3` | 23m28s | 21m41s | 17m32s | 17m20s |
| 2026-12-07T11:49Z | 47813952903 | 1 | `2bb441594` | 21m30s | 19m58s | 22m44s | 17m58s |
| 2026-12-07T17:20Z | 47877529952 | 1 | `34eec6726` | 22m30s | 20m53s | 16m02s | 18m06s |
| 2026-12-07T22:36Z | 47935831681 | 1 | `4013d73a7` | 22m59s | 22m36s | 22m59s | 15m01s |
| 2026-12-07T23:43Z | 47947059109 | 1 | `ea56f7bff` | 19m17s | 17m10s | 13m50s | 13m42s |
| 2026-12-08T01:12Z | 47960569363 | 1 | `beac76bc1` | 21m40s | 17m59s | 15m35s | 14m00s |
| 2026-12-08T01:45Z | 47965221254 | 1 | `952cabf49` | 19m58s | 17m45s | 14m11s | 14m27s |
| 2026-12-08T02:42Z | 47972977296 | 1 | `558b881d1` | 21m22s | 16m50s | 16m18s | |
| 2026-12-08T02:42Z | 47972977296 | 2 | `558b881d1` | 21m22s | 16m50s | 16m18s | 14m12s |
| 2026-12-08T03:13Z | 47977058350 | 1 | `41be5edd8` | 20m14s | 17m09s | 15m59s | 16m19s |
| 2026-12-08T03:59Z | 47982979024 | 1 | `1ff936752` | 20m58s | | 16m47s | 16m35s |
| 2026-12-08T03:59Z | 47982979024 | 2 | `1ff936752` | 20m58s | 17m08s | 16m47s | 16m35s |
| 2026-12-08T04:30Z | 47987035054 | 1 | `5ab78924c` | 21m40s | 15m35s | 16m51s | 15m20s |
| 2026-12-08T05:27Z | 47993066379 | 1 | `60036125b` | 17m50s | 17m47s | 16m43s | 16m01s |
| 2026-12-08T07:26Z | 48010602083 | 1 | `463105e7a` | 22m33s | 19m19s | 17m44s | 15m50s |
| 2026-12-08T08:31Z | 48019496684 | 1 | `5e2629531` | 22m02s | 18m42s | 15m04s | 17m56s |
| 2026-12-08T09:14Z | 48027206191 | 1 | `80ecfbcaf` | 18m59s | 19m57s | 15m53s | 17m14s |
| 2026-12-08T09:28Z | 48029834992 | 1 | `00fc0874c` | 21m57s | 18m38s | 14m38s | 15m18s |
| 2026-12-08T09:48Z | 48033171146 | 1 | `d4d7d7941` | 19m25s | 16m03s | 15m58s | 14m01s |
| 2026-12-08T10:29Z | 48040151155 | 1 | `51629ba38` | 19m56s | 16m23s | 18m00s | 14m02s |
| 2026-12-08T11:57Z | 48054691882 | 1 | `69cf1839f` | 19m55s | 17m44s | 16m48s | 14m18s |
| 2026-12-08T12:26Z | 48059682910 | 1 | `ab2db8a72` | 20m20s | 18m21s | 16m35s | 16m33s |
| 2026-12-08T15:51Z | 48098652377 | 1 | `989f2859a` | 21m56s | 19m39s | 17m46s | 16m52s |
| 2026-12-08T16:47Z | 48110325181 | 1 | `e9950d92b` | 19m09s | 19m01s | 20m53s | 14m17s |
| 2026-12-08T17:26Z | 48116776957 | 1 | `b2de887ba` | 19m52s | 19m00s | 16m53s | 18m35s |
| 2026-12-08T18:07Z | 48126466624 | 1 | `9eacb3779` | 21m02s | 18m37s | 17m24s | 14m54s |
| 2026-12-08T19:09Z | 48138685799 | 1 | `ee39f7fe7` | 18m54s | 15m53s | 23m16s | 19m24s |
| 2026-12-08T20:20Z | 48152434474 | 1 | `a21a54446` | 20m33s | 15m41s | 20m42s | 17m53s |
| 2026-12-08T22:12Z | 48173847387 | 1 | `73280b2cb` | 23m46s | 19m54s | 15m37s | 17m23s |
| 2026-12-08T22:41Z | 48173847387 | 2 | `73280b2cb` | 24m37s | 19m21s | 18m05s | 15m39s |
| 2026-12-08T23:07Z | 48183595517 | 1 | `5a2bcd0f2` | 22m21s | 18m15s | 16m33s | 16m21s |
| 2026-12-09T00:07Z | 48193107398 | 1 | `ea70632f3` | 22m18s | 16m38s | 16m01s | 15m09s |
| 2026-12-09T01:11Z | 48202653794 | 1 | `43c5ed803` | 25m33s | 19m24s | 17m14s | 16m13s |
| 2026-12-09T02:12Z | 48211139929 | 1 | `d80617119` | 23m46s | 20m21s | 15m38s | 14m12s |
| 2026-12-09T02:45Z | 48215585626 | 1 | `d5708285c` | 21m19s | 21m10s | 17m41s | 14m31s |
| 2026-12-09T05:59Z | 48240138196 | 1 | `59fdc3513` | 18m35s | 15m47s | 19m20s | 17m44s |
| 2026-12-09T07:48Z | 48255102481 | 1 | `a47d04d80` | 24m06s | 20m05s | 19m16s | 15m44s |
| 2026-12-09T09:28Z | 48271064276 | 1 | `946da1315` | 21m39s | 17m42s | 16m30s | 17m41s |
| 2026-12-09T11:04Z | 48287661989 | 1 | `c78b13201` | 20m41s | | 21m29s | 22m26s |
| 2026-12-09T11:53Z | 48295564180 | 1 | `21912ea9f` | 22m56s | 17m37s | 18m45s | 19m55s |
| 2026-12-09T15:12Z | 48333327450 | 1 | `25c90e3e8` | 20m40s | 20m31s | 18m30s | 19m39s |
| 2026-12-09T16:48Z | 48353625603 | 1 | `5c49c8e98` | 23m08s | 20m28s | 18m33s | 19m01s |
| 2026-12-09T17:47Z | 48365100942 | 1 | `890bd4064` | 24m42s | 19m19s | 16m01s | 18m16s |
| 2026-12-09T18:35Z | 48375730427 | 1 | `c006a7663` | 20m14s | 19m43s | 20m09s | 17m46s |
| 2026-12-09T20:24Z | 48397275164 | 1 | `c12bc0f41` | 20m57s | 18m42s | 18m25s | 17m00s |
| 2026-12-09T22:08Z | 48416965199 | 1 | `edf66a8c2` | 20m03s | 18m50s | 17m45s | 18m37s |
| 2026-12-09T23:00Z | 48426036292 | 1 | `9c045a9c4` | 23m46s | 19m43s | 15m32s | 19m36s |
| 2026-12-10T00:08Z | 48435905516 | 1 | `9237151d5` | 22m53s | 19m08s | 19m16s | 17m08s |
| 2026-12-10T01:40Z | 48450287078 | 1 | `ac04789fa` | 21m16s | 23m28s | 22m33s | 16m16s |
| 2026-12-10T04:00Z | 48468278698 | 1 | `9b862ec84` | 22m23s | 18m34s | 16m35s | 19m44s |
| 2026-12-10T04:46Z | 48474489562 | 1 | `b326bafb9` | 19m28s | 17m58s | 18m13s | 14m46s |
| 2026-12-10T06:06Z | 48484636216 | 1 | `95449dd84` | 21m03s | 18m16s | 18m44s | 14m47s |
| 2026-12-10T07:34Z | 48496837891 | 1 | `034ef53c9` | 20m55s | 19m57s | 21m37s | 13m53s |
| 2026-12-10T08:14Z | 48501747916 | 1 | `406892807` | 24m13s | 19m44s | 15m42s | 20m00s |
| 2026-12-10T08:54Z | 48509108103 | 1 | `9f2775b88` | 22m22s | 21m16s | 18m52s | 16m42s |
| 2026-12-10T09:02Z | 48510304360 | 1 | `c34e0f699` | 19m40s | 17m56s | 14m52s | 14m48s |
| 2026-12-10T09:28Z | 48514900735 | 1 | `70f12e064` | 24m16s | 18m11s | 18m19s | 19m36s |
| 2026-12-10T10:18Z | 48523578528 | 1 | `e30213b64` | 23m31s | 18m27s | 15m24s | 22m48s |
| 2026-12-10T10:50Z | 48529266597 | 1 | `2204fc895` | 22m55s | 21m18s | 19m23s | 16m37s |
| 2026-12-10T11:34Z | 48529266597 | 2 | `2204fc895` | 17m50s | 19m11s | 16m03s | 17m34s |
| 2026-12-10T13:28Z | 48556590421 | 1 | `dc4541344` | 23m40s | 16m46s | 17m00s | 17m41s |
| 2026-12-10T15:50Z | 48584400171 | 1 | `819c86acf` | 24m03s | 21m03s | 18m23s | 19m35s |
| 2026-12-10T17:01Z | 48598421534 | 1 | `4d9d1eeff` | 20m54s | 18m02s | 16m46s | 16m07s |
| 2026-12-10T17:51Z | 48609266013 | 1 | `19fa08a52` | 20m28s | 19m42s | 19m02s | 15m15s |
| 2026-12-10T18:42Z | 48618244552 | 1 | `501787542` | 22m54s | 18m59s | 17m54s | 15m43s |
| 2026-12-10T19:34Z | 48628690891 | 1 | `694156c6a` | 24m26s | 21m16s | 19m46s | 17m19s |
| 2026-12-10T20:12Z | 48637264025 | 1 | `38fd364cb` | 25m39s | 21m31s | 17m55s | 18m17s |
| 2026-12-10T21:18Z | 48649785418 | 1 | `90cf82931` | 20m01s | 17m45s | 19m58s | 16m49s |
| 2026-12-10T22:41Z | 48664849791 | 1 | `91451b2ee` | 20m33s | 19m30s | 18m20s | 17m53s |
| 2026-12-11T00:02Z | 48677995989 | 1 | `8f5a5b1a0` | 22m19s | 19m30s | 16m54s | 18m30s |
| 2026-12-11T01:03Z | 48684173192 | 1 | `5231536d1` | 21m57s | 21m04s | 18m01s | 17m58s |
| 2026-12-11T02:23Z | 48697659960 | 1 | `37db2098c` | 20m01s | 20m41s | 17m36s | 21m40s |
| 2026-12-11T04:52Z | 48712290403 | 2 | `28788bbb3` | 22m46s | 17m55s | 17m41s | 21m47s |
| 2026-12-11T05:14Z | 48717562314 | 1 | `eeee6a95b` | 26m16s | 19m52s | 19m33s | 20m04s |
| 2026-12-11T07:19Z | 48734517363 | 1 | `a26369daa` | 23m58s | 16m37s | 19m33s | 19m10s |
| 2026-12-11T08:03Z | 48741452192 | 1 | `015b96b6b` | 24m16s | 19m46s | 21m30s | 18m14s |
| 2026-12-11T09:06Z | 48750584472 | 1 | `25a06850d` | 24m10s | 21m07s | 19m58s | 18m57s |
| 2026-12-11T10:13Z | 48761548783 | 1 | `dab7f3e01` | 19m54s | 19m54s | 21m21s | 19m13s |
| 2026-12-11T11:53Z | 48777241384 | 1 | `1f6002fcd` | 25m25s | 21m58s | 19m18s | 16m29s |
| 2026-12-11T12:26Z | 48782364633 | 1 | `68091b996` | 21m47s | 16m43s | 20m46s | 20m59s |
| 2026-12-11T13:16Z | 48790333015 | 1 | `767b64a4c` | 24m37s | 17m18s | 19m27s | 17m39s |
| 2026-12-11T14:23Z | 48801821961 | 1 | `502d61ac4` | 26m34s | 23m06s | 22m34s | 18m49s |
| 2026-12-11T15:13Z | 48809909772 | 1 | `a050b1509` | 26m24s | 19m21s | 23m07s | 17m25s |
| 2026-12-11T15:13Z | 48809909772 | 2 | `a050b1509` | 26m24s | 19m21s | 23m07s | 17m25s |
| 2026-12-11T18:20Z | 48844359932 | 1 | `0e76c289b` | 24m46s | 21m55s | 22m08s | 20m44s |
| 2026-12-11T20:04Z | 48863568828 | 1 | `0cd3668ff` | 21m35s | 20m10s | 24m00s | 21m46s |
| 2026-12-11T21:27Z | 48879368358 | 1 | `745450c2c` | 28m19s | 18m38s | 18m36s | 21m49s |
| 2026-12-11T22:55Z | 48891546248 | 1 | `97b06de38` | 22m04s | 19m39s | 21m30s | 17m17s |
| 2026-12-11T23:48Z | 48899036425 | 1 | `2c9b7077e` | 27m14s | 24m47s | 20m54s | |
| 2026-12-12T00:02Z | 48901032765 | 1 | `db2892e63` | 22m50s | 22m13s | 19m19s | 18m01s |
| 2026-12-12T00:15Z | 48901862710 | 1 | `db607e4a5` | 22m18s | 22m45s | 19m40s | 19m41s |
| 2026-12-12T00:52Z | 48901032765 | 2 | `db2892e63` | 21m00s | 17m15s | 16m04s | 21m42s |
| 2026-12-12T01:38Z | 48901032765 | 3 | `db2892e63` | 21m32s | 19m28s | | 21m18s |
| 2026-12-12T04:03Z | 48928106997 | 1 | `39664c498` | 24m07s | 17m22s | 20m42s | 19m38s |
| 2026-12-12T07:09Z | 48945247654 | 1 | `fa953315b` | 22m49s | 21m06s | 21m05s | 20m18s |
| 2026-12-12T07:09Z | 48945247654 | 2 | `fa953315b` | 22m49s | 21m06s | 21m05s | 20m18s |
| 2026-12-12T08:03Z | 48950149914 | 1 | `ac456f66c` | 22m23s | 20m43s | | 23m21s |
| 2026-12-12T08:44Z | 48950149914 | 2 | `ac456f66c` | 21m19s | 20m57s | 16m52s | 19m49s |
| 2026-12-12T09:05Z | 48955640307 | 1 | `be35eb284` | 21m45s | 20m16s | 18m17s | 21m48s |
| 2026-12-12T10:16Z | 48962229867 | 1 | `e046af7ef` | 24m57s | 23m31s | 20m13s | 18m07s |
| 2026-12-12T10:16Z | 48962229867 | 2 | `e046af7ef` | 24m57s | 23m31s | 20m13s | 18m07s |
| 2026-12-12T12:11Z | 48972689156 | 1 | `4c84f1e9a` | 24m13s | 19m54s | 19m24s | 22m28s |
| 2026-12-12T12:42Z | 48972689156 | 2 | `4c84f1e9a` | 21m22s | 17m17s | 19m33s | 22m36s |
| 2026-12-12T14:18Z | 48984622252 | 1 | `3eda8cc01` | 24m48s | 19m24s | 21m44s | 20m49s |
| 2026-12-12T15:41Z | 48992899636 | 1 | `f9bd43cde` | 23m36s | 20m41s | 19m57s | 19m15s |
| 2026-12-12T17:12Z | 49002288377 | 1 | `586af241c` | 24m51s | 19m11s | 17m00s | 20m43s |
| 2026-12-12T19:36Z | 49014042465 | 1 | `62ea92f3d` | 25m32s | 24m39s | 18m26s | 17m32s |
| 2026-12-12T20:03Z | 49014042465 | 2 | `62ea92f3d` | 21m21s | 20m54s | 20m40s | 20m53s |
| 2026-12-12T20:26Z | 49014042465 | 3 | `62ea92f3d` | 23m34s | 17m45s | 21m38s | 22m35s |
| 2026-12-12T22:16Z | 49033262615 | 1 | `2c6147b72` | 24m20s | 20m43s | 17m27s | 18m31s |
| 2026-12-12T23:32Z | 49039595037 | 1 | `384383a36` | 25m46s | 21m02s | | 18m43s |
| 2026-12-13T00:16Z | 49044388455 | 1 | `3f1304288` | 30m12s | 22m12s | 26m03s | 27m26s |
| 2026-12-13T00:55Z | 49048259726 | 1 | `4fea999e5` | 24m52s | 19m54s | 21m18s | 19m40s |
| 2026-12-13T02:58Z | 49059103689 | 1 | `8a094275b` | 22m48s | 18m42s | 22m49s | 17m17s |
| 2026-12-13T05:35Z | 49072355388 | 1 | `31b8dc783` | 23m25s | 22m07s | 21m15s | 22m25s |
| 2026-12-13T06:23Z | 49076008966 | 1 | `280f4d750` | 20m13s | 18m29s | 18m46s | 21m55s |
| 2026-12-13T06:56Z | 49079168695 | 1 | `c7bc87eb1` | 24m11s | 20m16s | 17m02s | 18m21s |
| 2026-12-13T07:17Z | 49081047827 | 1 | `530d6387e` | 24m15s | 18m42s | 20m31s | 22m45s |
| 2026-12-13T07:56Z | 49083881187 | 1 | `238c1e7b5` | 28m30s | 20m33s | 20m53s | 20m07s |
| 2026-12-13T08:28Z | 49087266915 | 1 | `41f3d0caa` | 24m59s | 21m58s | 20m53s | 20m22s |
| 2026-12-13T10:04Z | 49096173061 | 1 | `beca3754f` | 20m52s | 21m36s | 19m38s | 18m59s |
| 2026-12-13T11:35Z | 49104598203 | 1 | `640a59e53` | 25m42s | 21m54s | 23m29s | 17m52s |
| 2026-12-13T13:42Z | 49116873110 | 1 | `cb083421c` | 26m00s | 19m56s | 21m35s | 20m34s |
| 2026-12-13T16:35Z | 49134371263 | 1 | `7341bcf68` | 28m57s | 26m02s | 29m56s | 27m30s |
| 2026-12-13T18:20Z | 49145238621 | 1 | `6af28cca2` | 21m29s | 22m42s | 24m10s | 18m13s |
| 2026-12-13T19:36Z | 49154260868 | 1 | `1f862a992` | 21m15s | 20m16s | 20m58s | 20m00s |
| 2026-12-13T20:12Z | 49157718063 | 1 | `2c1d01eaf` | 26m43s | 23m31s | 21m57s | 21m03s |
| 2026-12-13T20:51Z | 49162267933 | 1 | `b9319d034` | 24m32s | 19m10s | 21m14s | 21m29s |
| 2026-12-13T21:53Z | 49168883618 | 1 | `a733ef202` | 20m56s | 22m28s | 19m16s | 24m39s |
| 2026-12-13T22:25Z | 49171826711 | 1 | `c0007b0d2` | 27m07s | 18m08s | 20m45s | 19m37s |
| 2026-12-13T23:41Z | 49180250606 | 1 | `0e1ad0e1f` | 27m51s | 18m08s | 20m42s | 18m16s |
| 2026-12-14T01:06Z | 49188680767 | 1 | `d8310ca78` | 21m51s | 24m26s | 21m10s | 22m04s |
| 2026-12-14T04:13Z | 49210695485 | 1 | `34c394dc3` | 22m32s | 19m00s | 22m11s | 20m14s |
| 2026-12-14T06:22Z | 49226267716 | 1 | `35c3178e7` | 23m33s | 18m55s | 23m33s | 21m00s |
| 2026-12-14T07:40Z | 49236375883 | 1 | `0eb7b2736` | 24m12s | 20m32s | 23m34s | 17m55s |
| 2026-12-14T08:48Z | 49246581734 | 1 | `87c8a69d4` | 25m31s | 22m14s | 16m39s | 22m00s |
| 2026-12-11T04:18Z | 48712290403 | 1 | `28788bbb3` | | 22m03s | 19m30s | 19m39s |
