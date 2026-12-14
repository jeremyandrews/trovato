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
every job of the run stops at the same moment, well inside the limit.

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
| 2026-12-14T00:22:10Z | 49184436698 | 2 | 3 | 0m-29s | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:22:10Z | 49184436698 | 2 | 2 | 0m-29s | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:22:10Z | 49184436698 | 2 | 4 | 0m-29s | `09365de70` | superseded (run cancelled) |
| 2026-12-14T00:22:17Z | 49184436698 | 2 | 1 | 0m-36s | `09365de70` | superseded (run cancelled) |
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

The trend is up, slowly: each shard's daily mean rose by two to three minutes
over the week (shard 1 from 22 to 24, shard 4 from 16 to 21), and the worst
green shard reached 30 minutes on 2026-12-13. A healthy shard still finishes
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
did instead was write **61 to 63 GB** to the runner's disk in about twenty
minutes, nearly all of it the build: each of ~95 instrumented test binaries
links the whole kernel. That build was 8 to 13 minutes of every shard, and
it is the part a slow runner stretches most (run 49159843984's runner took
3 minutes for a 1 second migration step before the shard began).

## The cause

Slow, not hung. No test target hung: the one shard with a log (48262862119)
was still moving from target to target when it was cut, after a 27 minute
build on a cold cache, and the two shards of PR 592 that lost their logs had
passed on the same commit in 17 to 21 minutes. A green shard left ten of its
forty minutes; a shard on a slow runner, or with a cold build, spent them in
the build of ~95 separate instrumented binaries and the 63 GB it writes. For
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
