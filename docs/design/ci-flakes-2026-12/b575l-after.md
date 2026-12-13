# B575l after: moderation_workflows_test

The roundtrip test no longer takes `SITE_WIDE` and no longer builds the shared
app: it runs in its two scratch databases alongside the app start and the
other tests. Every assertion is kept.

Ten full local runs, libtest's `finished in`, sorted:

| Run | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Seconds | 8.03 | 8.11 | 8.19 | 8.31 | 8.33 | 8.44 | 8.62 | 8.74 | 9.28 | 9.33 |

Slowest 9.33 s against the 15 s limit: 37.8 percent under it (the goal is 30,
10.5 s). Before, the slowest was 13.46 s. The remaining time is the shared app
start, which every target pays. The weight stays at 5.0: the measurement is of
the whole target on 8 cores and does not justify lowering it.
