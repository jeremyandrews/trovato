# B575l after: moderation_workflows_test

The roundtrip test no longer takes `SITE_WIDE` and no longer builds the shared
app: it runs in its two scratch databases alongside the app start and the
other tests. Every assertion is kept.

Ten full local runs, libtest's `finished in` (the target's wall time),
sorted:

| Run | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Seconds | 8.03 | 8.11 | 8.19 | 8.31 | 8.33 | 8.44 | 8.62 | 8.74 | 9.28 | 9.33 |

Before, the slowest was 13.46 s on the same measure, so the wall time fell by
about 31 percent at the slowest run.

What this table does not show: the CI gate's own figure. It is the sum of the
tests' individual times in the faster pass, doubled, divided by the runner's
calibration, and it includes lock waits (see `b575l-causes.md`). These runs
recorded wall time only, so they do not give that figure, and 30 percent under
the 15 s line on the gate's measure is not shown by this table. The first
reading of it is the "Test time budgets" job on the head commit, quoted in the
pull request.

The remaining wall time is the shared app start (about 6 s, paid by every
target) plus the tests that still serialize on `SITE_WIDE` after it; the
runs above do not split the two. The weight stays at 5.0: nothing here
justifies lowering it.
